//! The design feature: the schematic and symbol canvases, the stimulus
//! library, and the dialogs that edit what they draw.

pub mod commands;
pub mod inspector;
pub mod navigator;
mod routed;
mod saved_output;
pub mod surface;
#[cfg(any(test, feature = "test-support"))]
pub mod test_host;
pub mod toolbar;

pub use routed::cancel_lets_go;

use egui::Context;
use rspice_schematic_editor::symbol_editor::commands::{
    SymbolEditAction, SymbolTransform, activate_tool,
};
use rspice_schematic_editor::symbol_editor::interaction::arm_stretch;
use rspice_schematic_editor::symbol_editor::session::SymbolTool;
use rspice_schematic_editor::view::pointer_target::{PointerTarget, select_pointer_target};

use crate::schematic::view::grid_snap_selection::run_snap_selection_to_grid;
use crate::schematic::view::label_reset::{reset_block_reason, run_reset_label_position};
use crate::schematic::view::select_same::{find_same_query, run_select_same, select_same_refusal};
use crate::schematic::view::selection_layout::{
    SelectionLayoutCommand, SelectionLayoutError, apply_selection_layout,
    selection_layout_availability,
};
use crate::schematic::view::selection_transform::{
    SelectionTransform, something_floats, turn_what_floats_or_selection,
};
use crate::schematic::view::sheet_visibility::{
    object_is_on_active_sheet, objects_of_kind_on_active_sheet,
};
use crate::schematic::view::standard_value_snap::{run_snap_to_standard_value, snap_block_reason};
use crate::schematic::view::{highlight_selected_net, selected_net, transient_annotation_status};
use crate::state::part_placement::PartPlacement;
use crate::state::stimulus_library::definition::{StimulusFamily, StimulusId, StimulusKind};
use crate::state::{
    CellViewRef, ComponentType, GridStyle, LibraryCellInstance, SchematicAnnotationVisibility,
    SymbolInterface, Tool,
};
use crate::workbench::app::actions::property_edit::{
    open_selected_object_properties_in, selected_object_properties_available_in,
};
use crate::workbench::app::actions::stimulus::on_source::{self, SourceVerb, SourceVerbRefusal};
use crate::workbench::app::actions::workspace::design_checks;
use crate::workbench::app::actions::workspace::symbol_document::{
    active_symbol_pin_finding_count, clear_active_symbol_pin_checks,
    create_schematic_pins_from_active_symbol, run_active_symbol_pin_checks,
    update_active_symbol_pins_from_contract,
};
use crate::workbench::app::actions::workspace::symbol_in_place::{
    SymbolInPlaceExit, in_place_session, selected_symbol_in_place_target,
};
use crate::workbench::app::actions::workspace::{
    NavigationParts, new_schematic_document, selected_hierarchy_master,
    selected_instance_veriloga_source,
};
use crate::workbench::app::actions::{
    activate_symbol_tool, arm_symbol_move, edit_selected_symbol_items, stimulus,
};
use crate::workbench::app::dialogs::cell_parameters;
use crate::workbench::app::dialogs::find_replace;
use crate::workbench::app::dialogs::grid_snap_routing::{self, open_grid_snap_routing_dialog};
use crate::workbench::app::dialogs::hierarchy::create::{
    CreateHierarchy, commit_create_hierarchy, open_create_hierarchy_dialog,
};
use crate::workbench::app::dialogs::hierarchy::descend::{self, DescendHierarchy};
use crate::workbench::app::dialogs::hierarchy::subcircuit_source;
use crate::workbench::app::dialogs::placement::bus_tap::open_bus_tap;
use crate::workbench::app::dialogs::placement::pin_port::open_create_pins;
use crate::workbench::app::dialogs::property_dialog::PropertyDialog;
use crate::workbench::app::dialogs::renumber;
use crate::workbench::app::dialogs::replace_instance::{
    NoReplacement, ReplaceInstance, open_replace_instance_dialog, replace_instance_available,
    replace_instance_refusal,
};
use crate::workbench::app::dialogs::selection::commands::{
    schematic_selection_has_live_object, select_schematic_objects_of_kind,
};
use crate::workbench::app::dialogs::selection::{array, bulk_edit, rename, shared_properties};
use crate::workbench::app::dialogs::stimulus_exchange;
use crate::workbench::app::dialogs::{
    object_properties, placement, rule_setup, stimulus_link, subcircuit_symbol, symbol_definition,
    visibility_options,
};
use crate::workbench::app::{
    arm_move_selection_in, arm_schematic_tool, arm_stretch_selection_in,
    join_collinear_wires_on_active_sheet, open_array_selection_dialog_in,
    schematic_editor_request_source,
};
use crate::workbench::app_state::SlotFacts;
use crate::workbench::framework::command_registry::{
    CommandAvailability, CommandSpec, ids, kept_sentence,
};
use crate::workbench::framework::dialogs::{DialogKey, Modality};
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureInspector, FeatureNavigator, FeatureRegistry,
    FeatureSurface, NoHandles, Reads, held_back,
};
use crate::workbench::framework::requests::{
    FocusNavigatorSearch, FocusPlacementSearch, ReplaceModel, SaveTraceAsStimulus,
};
use crate::workbench::slots::DesignState;
use crate::workbench::state::{Drawer, WorkbenchSession, Workspace};
use commands::DesignCommand;
use rspice_app_state::workbench::app::schematic::placement::schematic_to_place_on;

/// The design feature.
pub struct DesignFeature;

impl Feature for DesignFeature {
    type State = DesignState;
    type Session = WorkbenchSession;
    type Handles = NoHandles;
    /// The canvas's touch strip offers Rotate, Mirror, Undo, Redo and Fit as
    /// the dispatcher answers them, its guards included (Cancel, its other
    /// command button, is offered while an operation is live). The
    /// navigator's row menu and the inspector's netlist card offer Show in
    /// netlist as the dispatcher answers it.
    const FOREIGN_AVAILABILITY: &'static [crate::state::command_catalog::CommandKey] = &[
        DesignCommand::RotateSelection.key(),
        DesignCommand::MirrorSelectionHorizontal.key(),
        ids::UNDO,
        ids::REDO,
        ids::ZOOM_FIT,
        ids::SHOW_IN_NETLIST,
    ];

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<DesignCommand>();
        registry.dialogs(DIALOGS);
        registry.routed(routed::ROUTED);
        registry.routed_refusals(routed::ROUTED_REFUSALS);
        registry.toolbars(toolbar::TOOLBARS);
        registry.surface(FeatureSurface {
            show: surface::show_surface,
        });
        registry.navigator(FeatureNavigator {
            show: show_navigator,
        });
        registry.inspector(FeatureInspector {
            show: show_inspector,
            commit_pending_edit: commit_pending_inspector_section,
        });
    }
}

/// Draw the inspector of the design document in front: a symbol's
/// selection, or a schematic's.
fn show_inspector(cx: &mut Cx<'_, DesignFeature>, ui: &mut egui::Ui) {
    if cx.model.workspace.content.active_view_type() == Some(crate::state::ViewType::Symbol) {
        inspector::symbol::show(ui, cx);
    } else {
        inspector::show(ui, cx);
    }
}

/// Commit the inline edit the inspector holds, as a command that commits
/// one does before it runs.
fn commit_pending_inspector_section(cx: &mut Cx<'_, DesignFeature>, _: &egui::Context) {
    let _ =
        crate::workbench::app::actions::workspace::commit_pending_inspector_edit(cx.model, cx.wb);
}

/// Draw the navigator of the design document in front: a symbol's pins,
/// body and label anchors, or a schematic's hierarchy and shelf.
fn show_navigator(cx: &mut Cx<'_, DesignFeature>, ui: &mut egui::Ui) {
    if cx.model.workspace.content.active_view_type() == Some(crate::state::ViewType::Symbol) {
        navigator::symbol::show(ui, cx);
    } else {
        navigator::show(ui, cx);
    }
}

/// Whether the design command `command` can run here, and why not, as the
/// dispatcher answers it: hidden where the command is not offered, then the
/// shell's own guards, then the command's own answer, all read from what
/// `cx` holds as it is asked.
pub(in crate::workbench) fn own_command_availability(
    cx: &Cx<'_, DesignFeature>,
    command: DesignCommand,
) -> CommandAvailability {
    let reads = Reads::new(
        &*cx.state,
        &*cx.own,
        &*cx.model,
        &*cx.wb,
        &*cx.platform,
        &*cx.runs,
        cx.peers.results(),
        cx.commands,
    );
    if !command.offered(&reads) {
        return CommandAvailability::Hidden;
    }
    if let Some(reason) = held_back(command.spec().flags, &*cx.platform) {
        return CommandAvailability::Disabled(reason);
    }
    command.availability(&reads)
}

/// Whether the design command `command` would run if raised now: a design
/// command runs exactly when it is available.
pub(in crate::workbench) fn own_command_available(
    cx: &Cx<'_, DesignFeature>,
    command: DesignCommand,
) -> bool {
    own_command_availability(cx, command).is_available()
}

impl CommandSet for DesignCommand {
    type Feature = DesignFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// The schematic dialogs need a schematic or testbench in front of the
    /// reader; Design rule setup and Check design need only the project,
    /// which the registry already asks for. Rename names what it can act on; Replace instance and
    /// Create hierarchy name the first thing missing: the schematic, an
    /// editable one, then something in it to act on. Find and replace needs
    /// a schematic or testbench in front of the reader, editable or not, and
    /// does not name it. A placement needs an
    /// editable schematic or testbench in front of the reader.
    ///
    /// A verb of the Stimulus Library works from anywhere: it brings the
    /// library to the front and acts there. New, Import and Copy from
    /// another project need only a project that takes edits; Duplicate,
    /// Delete and Export a chosen stimulus as well; placing, a stimulus to
    /// place and a schematic that takes it. The verbs on placed sources need
    /// the schematic they are drawn on in front, then say what the selected
    /// sources lack for each verb.
    ///
    /// The select tool, the grid cycle and Check cellview act on a schematic
    /// or a symbol in front, where a symbol checks its pin contract; the grid
    /// styles and Fit content on a schematic alone.
    ///
    /// Moving up the hierarchy needs a schematic in front below its root;
    /// a descent needs a schematic in front, then something to descend
    /// into. Clearing needs a check to have run against the view in front,
    /// and the tour a finding to visit; an annotation needs a schematic.
    ///
    /// A turn or flip with a symbol in front acts on its selection, which
    /// must be editable and hold something; otherwise it, the snaps and the
    /// collinear join need an editable schematic or testbench, and a turn
    /// then needs a live object selected or a copy floating under the
    /// pointer, and Snap selection to grid something selected. Snapping to a
    /// standard value names what blocks it. A layout needs a schematic whose
    /// selection it can lay out, and choosing the series only the project.
    ///
    /// Selecting by kind needs a schematic with an object of the kind on its
    /// active sheet. Move, Stretch, Create array, the symbol swap and the
    /// interface update need an editable schematic or testbench, then a
    /// selection each can act on; the swap and the update name what they
    /// lack. Highlight net needs a schematic, then names what keeps it from
    /// one net. Properties needs one inspectable object: a symbol's one pin
    /// or shape, or a schematic object or instances its forms can open.
    ///
    /// The symbol canvas's tools and its save need an editable symbol in
    /// front; a pin turn also needs one pin selected alone, and the contract
    /// update an interface to reconcile with. Creating schematic pins needs
    /// a schematic that lacks one of the symbol's pins and names what is
    /// missing. Editing a symbol in place needs a schematic in front and an
    /// instance whose symbol can be, and names what it lacks; leaving needs
    /// a symbol edited in place in front.
    fn availability(self, reads: &Reads<'_, DesignFeature>) -> CommandAvailability {
        let schematic = schematic_editor(reads);
        let selected = reads.state.selected_stimulus_definition.is_some();
        let refusal = match self {
            Self::GridSnapRouting
                if schematic && reads.model.schematic.canvas_settings_change_blocked() =>
            {
                Some(grid_snap_routing::SETTINGS_BLOCKED)
            }
            Self::GridSnapRouting | Self::VisibilityOptions | Self::FitSchematicContent => {
                (!schematic).then_some("open a schematic or testbench")
            }
            Self::SelectTool | Self::CycleGrid | Self::CheckCellview => {
                let symbol = routed::symbol_editor(reads.wb.workspace, reads.model);
                (!schematic && !symbol).then_some("open a schematic, testbench or symbol")
            }
            // A symbol draws the schematic's grid, in the same style.
            Self::GridDots | Self::GridLines | Self::GridOff => {
                let symbol = routed::symbol_editor(reads.wb.workspace, reads.model);
                (!schematic && !symbol).then_some("open a schematic, testbench or symbol")
            }
            Self::SelectionBulkEdit => (!schematic).then_some("open a schematic project"),
            Self::RuleSetup | Self::CheckDesign => None,
            Self::RenameSelection if reads.wb.workspace == Workspace::Stimulus => {
                if reads.model.stimuli_refusal().is_some() {
                    Some("the project is open read-only")
                } else {
                    (!selected).then_some("select a stimulus")
                }
            }
            Self::RenameSelection
                if schematic && rename::rename_selection_available(reads.model) =>
            {
                None
            }
            Self::RenameSelection => {
                Some("select one editable component, net label, or declared bus")
            }
            Self::CellParameters => cell_parameters::unavailable(reads.model),
            Self::RenumberParts => (!(schematic && renumber::renumber_available(reads.model)))
                .then_some("open an editable schematic"),
            Self::ReplaceInstance | Self::CreateHierarchy if !schematic => {
                Some("open an editable schematic or testbench")
            }
            // An instance no other part can stand in for is greyed with why
            // none passes the form's checks, rather than opening nothing.
            Self::ReplaceInstance if replace_instance_available(reads.model) => {
                replace_instance_refusal(&reads.state.property_registry, reads.model)
                    .map(NoReplacement::reason)
            }
            Self::CreateHierarchy if reads.model.create_hierarchy_available() => None,
            Self::ReplaceInstance | Self::CreateHierarchy
                if reads.model.schematic_edit_read_only() =>
            {
                Some(read_only_reason(reads.model))
            }
            Self::CreateHierarchy => Some(
                "select one or more instances, with no port, probe, bus, tap or piece of a wire",
            ),
            Self::ReplaceInstance => Some("select an editable object"),
            // The new part is placed on the drawing in front.
            Self::SymbolForSubcircuit if !schematic => {
                Some("open an editable schematic or testbench")
            }
            Self::SymbolForSubcircuit if reads.model.drawing_in_front_read_only() => {
                Some("the active schematic is read-only")
            }
            Self::SymbolForSubcircuit
                if !reads
                    .model
                    .library_manager
                    .libraries_by_key()
                    .any(|(_, library)| !library.read_only) =>
            {
                Some("no library can be written to")
            }
            Self::SymbolForSubcircuit => (!reads
                .model
                .model_library_manager
                .catalog()
                .libraries()
                .any(|library| !library.subcircuits.is_empty()))
            .then_some("this project holds no subcircuit"),
            // The new cell goes in a library the reader may write.
            Self::ImportLtspiceSymbol if reads.model.safe_mode.project_read_only() => {
                Some("the project is read-only")
            }
            Self::ImportLtspiceSymbol => (!reads
                .model
                .library_manager
                .libraries_by_key()
                .any(|(_, library)| !library.read_only))
            .then_some("no library can be written to"),
            // Find works on what can only be read; its Replace row says why
            // nothing there can change.
            Self::FindReplace => (!schematic).then_some("open a schematic or testbench"),
            Self::FindNext | Self::FindPrevious if !schematic => {
                Some("open a schematic or testbench")
            }
            Self::FindNext | Self::FindPrevious => {
                let find = reads.wb.navigator_filter().trim();
                if find.is_empty() {
                    Some("type what to find in the Navigator's search box")
                } else {
                    find_replace::find_step_refusal(find, &reads.state.find_replace, reads.model)
                        .map(|refusal| kept_sentence(&refusal))
                }
            }
            // A symbol edited in place is a level below its sheet: going up
            // leaves it, as Return does.
            Self::AscendHierarchy
                if routed::symbol_editor(reads.wb.workspace, reads.model)
                    && in_place_session(&reads.state.symbol.in_place, reads.model).is_some() =>
            {
                reads.state.symbol.editor.draft_activity()
            }
            Self::AscendHierarchy if !schematic => Some("open a schematic or testbench"),
            Self::AscendHierarchy => (reads.model.workspace.content.hierarchy_stack.len() <= 1)
                .then_some("already at top hierarchy"),
            Self::DescendHierarchy | Self::DescendHierarchyDirect if !schematic => {
                Some("open a schematic or testbench")
            }
            // A Verilog-A instance opens the form on its module, a
            // subcircuit instance on its text, and a cell with only a symbol
            // to edit that symbol in place.
            Self::DescendHierarchy => (selected_hierarchy_master(reads.model).is_none()
                && selected_instance_veriloga_source(reads.model).is_none()
                && subcircuit_source::selected_instance_subcircuit(reads.model).is_none()
                && descend::selected_symbol_only_instance(reads.model).is_none())
            .then_some("select one hierarchical, Verilog-A or subcircuit instance"),
            // The direct route opens what the instance is an instance of, as
            // its context-menu row does: a Verilog-A instance's module opens
            // as its cell view, and a subcircuit's text opens to read.
            Self::DescendHierarchyDirect => (selected_hierarchy_master(reads.model).is_none()
                && selected_instance_veriloga_source(reads.model).is_none()
                && subcircuit_source::selected_instance_subcircuit(reads.model).is_none())
            .then_some("select one hierarchical, Verilog-A or subcircuit instance"),
            Self::ClearChecks => (!check_results_stand(reads)).then_some("no check has run"),
            Self::NextViolation | Self::PreviousViolation => violation_tour_refusal(reads),
            Self::AnnotateOperatingPoint | Self::AnnotateTransientVoltages => {
                (!schematic).then_some("open a schematic or testbench")
            }
            Self::RotateSelection
            | Self::RotateSelectionCounterClockwise
            | Self::MirrorSelectionHorizontal
            | Self::MirrorSelectionVertical
            | Self::SnapSelectionToGrid
                if routed::symbol_editor(reads.wb.workspace, reads.model) =>
            {
                if reads.model.active_view_read_only() {
                    Some("the symbol is read-only")
                } else {
                    (reads.state.symbol.editor.effective_selection().is_empty())
                        .then_some("select an editable object")
                }
            }
            // A symbol lines up and spaces out its own pins, shapes and labels.
            Self::AlignSelectionLeft
            | Self::AlignSelectionCenter
            | Self::AlignSelectionRight
            | Self::AlignSelectionTop
            | Self::AlignSelectionMiddle
            | Self::AlignSelectionBottom
            | Self::DistributeSelectionHorizontal
            | Self::DistributeSelectionVertical
                if routed::symbol_editor(reads.wb.workspace, reads.model) =>
            {
                let selected = reads.state.symbol.editor.effective_selection().len();
                let required = layout_command(self).map_or(2, |command| command.minimum_objects());
                if reads.model.active_view_read_only() {
                    Some("the symbol is read-only")
                } else if selected >= required {
                    None
                } else if required > 2 {
                    Some("select at least three objects")
                } else {
                    Some("select at least two objects")
                }
            }
            // Move carries a symbol's own selection.
            Self::MoveSelection if routed::symbol_editor(reads.wb.workspace, reads.model) => {
                if reads.model.active_view_read_only() {
                    Some("the symbol is read-only")
                } else {
                    reads
                        .state
                        .symbol
                        .editor
                        .effective_selection()
                        .is_empty()
                        .then_some("select what to move")
                }
            }
            // Stretch takes hold of a selected shape's handle under the pointer.
            Self::StretchSelection if routed::symbol_editor(reads.wb.workspace, reads.model) => {
                let selection = reads.state.symbol.editor.effective_selection();
                if reads.model.active_view_read_only() {
                    Some("the symbol is read-only")
                } else {
                    selection.shapes.is_empty().then_some("select a shape")
                }
            }
            Self::RotateSelection
            | Self::RotateSelectionCounterClockwise
            | Self::MirrorSelectionHorizontal
            | Self::MirrorSelectionVertical
            | Self::SnapSelectionToGrid
            | Self::SnapToStandardValue
            | Self::ResetLabelPosition
            | Self::JoinCollinearWires
            | Self::ArrangeNetLabels
            | Self::CleanUpSchematic
                if !schematic =>
            {
                Some("open an editable schematic or testbench")
            }
            Self::RotateSelection
            | Self::RotateSelectionCounterClockwise
            | Self::MirrorSelectionHorizontal
            | Self::MirrorSelectionVertical
            | Self::SnapSelectionToGrid
            | Self::JoinCollinearWires
            | Self::ArrangeNetLabels
            | Self::CleanUpSchematic
                if reads.model.schematic_edit_read_only() =>
            {
                Some(read_only_reason(reads.model))
            }
            Self::RotateSelection
            | Self::RotateSelectionCounterClockwise
            | Self::MirrorSelectionHorizontal
            | Self::MirrorSelectionVertical => {
                (!schematic_selection_has_live_object(&reads.model.schematic)
                    && !something_floats(reads.state, &reads.model.schematic)
                    && hover_fallback(reads.state, reads.model).is_none())
                .then_some("select an editable object")
            }
            Self::SnapSelectionToGrid => reads
                .model
                .schematic
                .session
                .editor
                .selection
                .is_empty()
                .then_some("select an editable object"),
            Self::JoinCollinearWires
            | Self::ArrangeNetLabels
            | Self::CleanUpSchematic
            | Self::SetStandardValueSeries(_) => None,
            Self::AlignMatchingPins => {
                if schematic {
                    selection_layout_availability(
                        reads.model,
                        SelectionLayoutCommand::AlignMatchingPins,
                    )
                    .err()
                    .map(|err| err.message())
                } else {
                    Some("open an editable schematic or testbench")
                }
            }
            Self::SnapToStandardValue => snap_block_reason(reads.model),
            Self::ResetLabelPosition => reset_block_reason(reads.model),
            Self::AlignSelectionLeft
            | Self::AlignSelectionCenter
            | Self::AlignSelectionRight
            | Self::AlignSelectionTop
            | Self::AlignSelectionMiddle
            | Self::AlignSelectionBottom
            | Self::DistributeSelectionHorizontal
            | Self::DistributeSelectionVertical => {
                // The layout's own refusal says what the selection lacks:
                // a third object to distribute, or a conductor taken out.
                if schematic {
                    layout_command(self).and_then(|command| {
                        selection_layout_availability(reads.model, command)
                            .err()
                            .map(|refusal| refusal.message())
                    })
                } else {
                    Some("open an editable schematic or testbench")
                }
            }
            Self::SelectOfKind(_)
            | Self::SelectionFilter(_)
            | Self::SelectSame(_)
            | Self::FindSameInDesign
                if !schematic =>
            {
                Some("open a schematic or testbench")
            }
            Self::SelectionFilter(_) => None,
            Self::SelectOfKind(kind) => objects_of_kind_on_active_sheet(reads.model, kind)
                .is_empty()
                .then_some(kind.absent()),
            Self::SelectSame(criterion) => select_same_refusal(reads.state, reads.model, criterion),
            Self::FindSameInDesign => find_same_query(reads.state, reads.model).err(),
            Self::MoveSelection
            | Self::StretchSelection
            | Self::ArraySelection
            | Self::SwapToRSpiceSymbols
            | Self::UpdateInstanceInterface
            | Self::UpdateAllInstanceInterfaces
                if !schematic =>
            {
                Some("open an editable schematic or testbench")
            }
            Self::MoveSelection
            | Self::StretchSelection
            | Self::ArraySelection
            | Self::SwapToRSpiceSymbols
            | Self::UpdateInstanceInterface
            | Self::UpdateAllInstanceInterfaces
                if reads.model.schematic_edit_read_only() =>
            {
                Some(read_only_reason(reads.model))
            }
            Self::MoveSelection => (!reads.model.schematic.has_live_movable_selection()
                && hover_fallback(reads.state, reads.model).is_none())
            .then_some("select an editable object"),
            Self::StretchSelection => {
                if hover_fallback(reads.state, reads.model).is_some() {
                    None
                } else {
                    crate::workbench::app::dialogs::selection::stretch::stretch_refusal(reads.model)
                }
            }
            Self::ArraySelection => {
                crate::workbench::app::dialogs::selection::array::array_source_refusal(reads.model)
            }
            Self::SwapToRSpiceSymbols => (!reads
                .model
                .schematic
                .can_swap_to_rspice_symbols(|id| object_is_on_active_sheet(reads.model, id)))
            .then_some("no part here draws an imported symbol"),
            // The repair is offered exactly where the deck refuses: the
            // schematic itself answers whether the selected instance still
            // presents its master's interface, so a live row and a netlist
            // defect can never disagree. Its refusal names that condition
            // rather than the one the editing family reports.
            Self::UpdateInstanceInterface => {
                (!reads.model.schematic.selected_instance_interface_is_stale(
                    &reads.model.library_manager,
                    &reads.model.workspace.content.schematic_buffers,
                ))
                .then_some("select one instance whose master interface changed after it was placed")
            }
            // The same staleness answer the deck gives, for every instance of
            // the drawing at once.
            Self::UpdateAllInstanceInterfaces => reads
                .model
                .schematic
                .stale_instance_interfaces(
                    &reads.model.library_manager,
                    &reads.model.workspace.content.schematic_buffers,
                )
                .is_empty()
                .then_some("every instance matches its master's current interface"),
            Self::HighlightNet if !schematic => Some("open a schematic or testbench"),
            // What the command would refuse with is the reason.
            Self::HighlightNet => selected_net(
                reads.model,
                reads.state.schematic_visibility.net_highlighting,
            )
            .err(),
            // A symbol's pins, shapes and labels are edited in the Inspector,
            // which shows whatever is selected; there is no dialog to open.
            Self::ObjectProperties if routed::symbol_editor(reads.wb.workspace, reads.model) => {
                Some("the Inspector edits what is selected in a symbol")
            }
            Self::ObjectProperties => {
                let registry = &reads.state.property_registry;
                let inspectable = schematic
                    && (selected_object_properties_available_in(registry, reads.model)
                        || shared_properties::shared_properties_available(registry, reads.model));
                (!inspectable).then_some("select one inspectable object")
            }
            Self::SymbolPinTool
            | Self::SymbolPolylineTool
            | Self::SymbolRectangleTool
            | Self::SymbolCircleTool
            | Self::SymbolArcTool
            | Self::SymbolPolygonTool
            | Self::SymbolTextTool => symbol_edit_refusal(reads),
            // Nothing to reconcile against without a declared interface, and
            // the command must say so by reporting unavailable rather than
            // opening on an empty contract.
            Self::SymbolUpdatePinsFromContract if symbol_edit_refusal(reads).is_some() => {
                symbol_edit_refusal(reads)
            }
            Self::SymbolUpdatePinsFromContract => {
                let active = &reads.model.workspace.content.active_view;
                match reads.model.symbol_interface(active) {
                    SymbolInterface::Declared(ports) if !ports.is_empty() => None,
                    SymbolInterface::SymbolDefined => Some("the symbol defines its own pins"),
                    SymbolInterface::Declared(_) => {
                        Some(match reads.model.symbol_contract_source(active) {
                            "module" => "the module declares no pins",
                            "model" => "the model declares no pins",
                            _ => "the schematic declares no pins",
                        })
                    }
                }
            }
            // The other direction: offered only beside a schematic that
            // lacks one of the symbol's pins, and named for what is missing.
            Self::SymbolCreateSchematicPins if symbol_edit_refusal(reads).is_some() => {
                symbol_edit_refusal(reads)
            }
            Self::SymbolCreateSchematicPins => reads
                .model
                .symbol_pins_missing_from_schematic(&reads.model.workspace.content.active_view)
                .err(),
            Self::SymbolSnapToGrid | Self::SymbolGridSpacing(_) => {
                (!routed::symbol_editor(reads.wb.workspace, reads.model)).then_some("open a symbol")
            }
            Self::EditSymbolInPlace => match selected_symbol_in_place_target(reads.model) {
                Ok(_) if schematic => None,
                Ok(_) => Some("select one instance"),
                Err(refusal) => Some(refusal.reason()),
            },
            Self::ExitSymbolInPlace => {
                if !routed::symbol_editor(reads.wb.workspace, reads.model)
                    || in_place_session(&reads.state.symbol.in_place, reads.model).is_none()
                {
                    Some("no symbol is being edited in place")
                } else {
                    // Return finishes what is being drawn or typed first.
                    reads.state.symbol.editor.draft_activity()
                }
            }
            _ if self.places() && !schematic => Some("open an editable schematic or testbench"),
            // A probe plots what a run holds and writes nothing, so it works on
            // a view that refuses edits.
            _ if self.places()
                && self != Self::PlaceProbe
                && reads.model.drawing_in_front_read_only() =>
            {
                Some("the active schematic is read-only")
            }
            // A drawing outside the design the test simulates has no
            // signal of the run to probe.
            Self::PlaceProbe => crate::schematic::view::probe_tool_refusal(reads.model)
                .map(|refusal| kept_sentence(&refusal)),
            Self::PlaceInstance
            | Self::PlaceWire
            | Self::PlaceBus
            | Self::PlaceBusTap
            | Self::PlaceJunction
            | Self::PlaceNoConnect
            | Self::PlaceLabel
            | Self::PlaceOffSheetConnector
            | Self::PlaceText
            | Self::PlaceSpiceDirective
            | Self::PlaceRectangle
            | Self::PlaceLine
            | Self::PlacePolygon
            | Self::PlaceArc
            | Self::PlacePin
            | Self::PlaceResistor
            | Self::PlaceCapacitor
            | Self::PlaceInductor
            | Self::PlaceDiode
            | Self::PlaceGround
            | Self::PlaceVoltageSource
            | Self::PlaceCurrentSource => None,
            // The library's verbs open it and act there, wherever they are
            // asked for; the source verbs act on the sources selected on the
            // schematic in front.
            Self::NewStimulusDefinition
            | Self::DuplicateStimulusDefinition
            | Self::DeleteStimulusDefinition
            | Self::ImportStimuli
            | Self::CopyStimuliFromProject
                if reads.model.safe_mode.project_read_only() =>
            {
                Some("the project is open read-only")
            }
            Self::NewStimulusDefinition | Self::ImportStimuli | Self::CopyStimuliFromProject => {
                None
            }
            // A delete refused before its question asks is greyed with why.
            Self::DeleteStimulusDefinition if selected => reads
                .model
                .stimuli_delete_refusal(&stimulus::chosen_stimuli(
                    reads.state.selected_stimulus_definition.as_deref(),
                    &reads.state.stimulus_browser,
                    reads.model,
                ))
                .map(|refusal| kept_sentence(&refusal)),
            // Writing a file reads the project, so a read-only one exports.
            Self::ExportStimuli
            | Self::DuplicateStimulusDefinition
            | Self::DeleteStimulusDefinition => {
                (!selected).then_some(choose_a_stimulus(reads.wb.workspace))
            }
            Self::PlaceSourceFromDefinition => {
                crate::workbench::app::actions::stimulus_placement::placement_refusal(reads.model)
                    .or_else(|| (!selected).then_some(choose_a_stimulus(reads.wb.workspace)))
            }
            Self::UseStimulusOnSource => {
                source_verb_refusal(SourceVerb::Use, schematic, reads.model)
            }
            Self::SaveSourceAsStimulus => {
                source_verb_refusal(SourceVerb::Save, schematic, reads.model)
            }
            Self::MakeSourceLocalCopy => {
                source_verb_refusal(SourceVerb::MakeLocalCopy, schematic, reads.model)
            }
            Self::OpenSourceStimulus => {
                source_verb_refusal(SourceVerb::Open, schematic, reads.model)
            }
        };
        refusal.map_or(
            CommandAvailability::Available,
            CommandAvailability::Disabled,
        )
    }

    /// The grid styles are one choice: the style the schematic draws is the
    /// one checked. Each annotation is checked while the schematic shows it,
    /// the standard-value series while the project steps along it, and each
    /// kind of object while the selection filter takes it.
    fn checked(self, reads: &Reads<'_, DesignFeature>) -> Option<bool> {
        let annotations = reads.state.schematic_visibility.annotations;
        let style = match self {
            Self::GridDots => GridStyle::Dots,
            Self::GridLines => GridStyle::Lines,
            Self::GridOff => GridStyle::Off,
            Self::AnnotateOperatingPoint => {
                return Some(annotations == SchematicAnnotationVisibility::OperatingPoint);
            }
            Self::AnnotateTransientVoltages => {
                return Some(annotations == SchematicAnnotationVisibility::TransientVoltages);
            }
            Self::SetStandardValueSeries(series) => {
                return Some(reads.model.workspace.content.standard_value_series == series);
            }
            Self::SymbolSnapToGrid => return Some(reads.state.symbol.editor.snap_to_grid),
            Self::SymbolGridSpacing(spacing) => {
                return Some(reads.state.symbol.editor.grid_spacing == spacing);
            }
            Self::SelectionFilter(kind) => {
                return Some(kind.taken(reads.state.schematic_selection_filter));
            }
            _ => return None,
        };
        Some(reads.state.grid == style)
    }

    fn execute(self, cx: &mut Cx<'_, DesignFeature>) {
        match self {
            // The palette and the menus name no type: a pulse is the
            // stimulus a new test most often starts from. The toolbar's New
            // and the list's menus ask for the type.
            Self::NewStimulusDefinition => {
                into_library(cx.wb);
                stimulus::new_definition(
                    StimulusFamily::Pulse,
                    StimulusKind::Voltage,
                    cx.state.stimulus_parts(),
                    cx.model,
                    cx.wb,
                );
            }
            Self::DuplicateStimulusDefinition => {
                into_library(cx.wb);
                let chosen = chosen_stimuli(cx);
                stimulus::duplicate_definitions(
                    &chosen,
                    cx.state.stimulus_parts(),
                    cx.model,
                    cx.wb,
                );
            }
            Self::DeleteStimulusDefinition => {
                into_library(cx.wb);
                let chosen = chosen_stimuli(cx);
                stimulus::request_delete(chosen, cx.state.stimulus_parts(), cx.model, cx.wb);
            }
            Self::PlaceSourceFromDefinition => {
                stimulus::place_selected_definition(
                    cx.state.selected_stimulus_definition.as_deref(),
                    cx.model,
                    cx.wb,
                );
            }
            Self::ImportStimuli => {
                into_library(cx.wb);
                cx.state.stimulus_exchange.request_import();
            }
            Self::CopyStimuliFromProject => {
                into_library(cx.wb);
                cx.state.stimulus_exchange.request_copy_from_project();
            }
            Self::ExportStimuli => {
                into_library(cx.wb);
                let chosen = chosen_stimuli(cx);
                // A data table file that is not on disk is found by reading it.
                if let Err(refusal) = cx.state.stimulus_exchange.request_export(cx.model, &chosen) {
                    cx.model.report_failure("Stimuli not exported", refusal);
                }
            }
            Self::GridSnapRouting => {
                open_grid_snap_routing_dialog(
                    &mut cx.state.grid_snap_routing,
                    cx.state.grid,
                    cx.model,
                    cx.wb,
                );
            }
            Self::VisibilityOptions => {
                visibility_options::open_display_options(
                    &mut cx.state.schematic_visibility_dialog,
                    cx.state.schematic_visibility,
                    cx.state.drawing_sheet_layers,
                );
            }
            Self::SelectionBulkEdit => bulk_edit::open_selection_bulk_edit_dialog(
                &mut cx.state.selection_bulk_edit,
                &cx.state.schematic_bulk_edit_filters,
                cx.model,
            ),
            Self::RuleSetup => {
                rule_setup::open_rule_setup(&mut cx.state.rule_setup, cx.model, cx.wb, cx.platform)
            }
            Self::CellParameters => DesignFeature::edit_cell_parameters(cx),
            Self::RenumberParts => renumber::open_renumber_dialog(&mut cx.state.renumber_parts),
            Self::CleanUpSchematic => cx.state.cleanup.preview(cx.model),
            // In the library, the open stimulus's name opens in its row.
            Self::RenameSelection if cx.wb.workspace == Workspace::Stimulus => {
                let library = &cx.model.workspace.content.stimulus_library;
                if let Some(open) = cx
                    .state
                    .selected_stimulus_definition
                    .as_deref()
                    .and_then(|name| library.by_name(name))
                {
                    let (id, name) = (open.id(), open.name().to_owned());
                    cx.state.stimulus_browser.start_rename(id, &name);
                }
            }
            Self::RenameSelection => {
                rename::open_selected_object_rename(
                    &mut cx.state.rename_selection,
                    cx.state.object_properties.open || cx.state.tabbed_property_dialog.open,
                    cx.model,
                );
            }
            Self::ReplaceInstance => open_replace_instance_dialog(
                &mut cx.state.replace_instance,
                &cx.state.property_registry,
                cx.model,
                cx.wb,
            ),
            Self::CreateHierarchy => {
                open_create_hierarchy_dialog(&mut cx.state.create_hierarchy, cx.model);
            }
            Self::ImportLtspiceSymbol => symbol_definition::open_symbol_import_dialog(
                &mut cx.state.symbol_import,
                cx.model,
                cx.wb,
                cx.platform,
            ),
            Self::SymbolForSubcircuit => subcircuit_symbol::open_subcircuit_symbol_dialog(
                &mut cx.state.subcircuit_symbol,
                cx.model,
                cx.wb,
                (None, cx.peers.models().selected_model()),
                None,
                Some(cx.model.workspace.content.active_view.clone()),
            ),
            // Find and its Replace row are the Navigator's: it comes forward
            // with the Replace row unfolded and the search box focused.
            Self::FindReplace => {
                cx.state.find_replace.replacing = true;
                cx.wb.activate(Workspace::Design);
                cx.wb.navigator_visible = true;
                cx.wb.drawer = Some(Drawer::Navigator);
                cx.state.show_navigator();
                cx.wb.outbox.push(FocusNavigatorSearch);
            }
            // What the search box holds is what is found, as Enter there
            // steps through it.
            Self::FindNext | Self::FindPrevious => {
                let find = cx.wb.navigator_filter().trim().to_owned();
                crate::workbench::app::dialogs::find_replace::step_hit(
                    cx.state,
                    cx.model,
                    cx.wb,
                    cx.runs,
                    &find,
                    self == Self::FindNext,
                );
            }
            Self::PlaceInstance => {
                cx.wb.activate(Workspace::Design);
                cx.wb.navigator_visible = true;
                cx.wb.drawer = Some(Drawer::Navigator);
                cx.state.show_component_shelf();
                cx.wb.outbox.push(FocusPlacementSearch);
            }
            Self::PlaceWire => arm_tool(cx, Tool::Wire),
            Self::PlaceBus => arm_tool(cx, Tool::Bus),
            Self::PlaceBusTap => {
                cx.wb.activate(Workspace::Design);
                open_bus_tap(&mut cx.state.bus_tap, cx.model, cx.state.canvas_hover);
            }
            Self::PlaceJunction => arm_tool(cx, Tool::Junction),
            Self::PlaceNoConnect => arm_tool(cx, Tool::NoConnect),
            Self::PlaceLabel => arm_tool(cx, Tool::Label),
            Self::PlaceOffSheetConnector => arm_tool(cx, Tool::OffSheetConnector),
            Self::PlaceProbe => arm_tool(cx, Tool::Probe),
            Self::PlaceText => {
                cx.wb.activate(Workspace::Design);
                let source = schematic_editor_request_source(&*cx.model);
                cx.state.design_note.open(source);
            }
            Self::PlaceSpiceDirective => {
                cx.wb.activate(Workspace::Design);
                let source = schematic_editor_request_source(&*cx.model);
                cx.state.design_note.open_spice_directive(source);
            }
            Self::PlaceRectangle | Self::PlaceLine | Self::PlacePolygon | Self::PlaceArc => {
                let kind = self
                    .documentation_shape()
                    .expect("every shape command names its shape");
                match placement::documentation_shape::arm_documentation_shape(cx.model, kind) {
                    // Arming again as every tool arms lets go of a Move,
                    // Stretch or Array in progress and keeps the shape.
                    Ok(()) => arm_tool(cx, Tool::DocumentationShape),
                    Err(refusal) => cx.wb.prompt_warning(refusal),
                }
            }
            Self::PlacePin => {
                cx.wb.activate(Workspace::Design);
                open_create_pins(&mut cx.state.pin_port, cx.model);
            }
            Self::PlaceResistor => arm_tool(cx, Tool::Place(ComponentType::Resistor)),
            Self::PlaceCapacitor => arm_tool(cx, Tool::Place(ComponentType::Capacitor)),
            Self::PlaceInductor => arm_tool(cx, Tool::Place(ComponentType::Inductor)),
            Self::PlaceDiode => arm_tool(cx, Tool::Place(ComponentType::Diode)),
            Self::PlaceGround => arm_tool(cx, Tool::Place(ComponentType::Ground)),
            Self::PlaceVoltageSource => arm_tool(cx, Tool::Place(ComponentType::VoltageSource)),
            Self::PlaceCurrentSource => arm_tool(cx, Tool::Place(ComponentType::CurrentSource)),
            Self::SelectTool => {
                if routed::symbol_editor(cx.wb.workspace, cx.model) {
                    activate_tool(&mut cx.state.symbol.editor, SymbolTool::Select, None, &[]);
                } else {
                    arm_tool(cx, Tool::Select);
                }
            }
            Self::FitSchematicContent => {
                let editor = &mut cx.model.schematic.session.editor;
                editor.needs_fit = true;
                editor.needs_drawing_sheet_fit = false;
            }
            // G changes only what the canvas shows: snap pitch and target
            // classes stay with Grid, snap and wire routing.
            // A symbol shows the same grid style as the schematic.
            Self::CycleGrid => {
                cx.state.cycle_grid_style();
            }
            Self::GridDots => cx.state.set_grid_style(GridStyle::Dots),
            Self::GridLines => cx.state.set_grid_style(GridStyle::Lines),
            Self::GridOff => cx.state.set_grid_style(GridStyle::Off),
            Self::UseStimulusOnSource => take_source_verb(cx, SourceVerb::Use),
            Self::SaveSourceAsStimulus => take_source_verb(cx, SourceVerb::Save),
            Self::MakeSourceLocalCopy => take_source_verb(cx, SourceVerb::MakeLocalCopy),
            Self::OpenSourceStimulus => take_source_verb(cx, SourceVerb::Open),
            Self::AscendHierarchy
                if in_place_session(&cx.state.symbol.in_place, cx.model).is_some() =>
            {
                navigation(cx).request_symbol_in_place_exit(SymbolInPlaceExit::Parent);
            }
            Self::AscendHierarchy => navigation(cx).ascend_workspace_level(),
            Self::DescendHierarchy => {
                descend::open_descend_hierarchy_dialog(
                    &mut cx.state.descend_hierarchy,
                    cx.model,
                    cx.wb,
                );
            }
            Self::DescendHierarchyDirect => descend_direct(cx),
            Self::ClearChecks => {
                if routed::symbol_editor(cx.wb.workspace, cx.model) {
                    clear_active_symbol_pin_checks(cx.model);
                } else {
                    let facts = check_facts(cx);
                    cx.model.clear_active_design_check(facts);
                }
                cx.model.design_checks.drc_results = None;
                cx.model.design_checks.drc_checked_version = 0;
            }
            // A symbol in front has its pins checked against its schematic.
            Self::CheckCellview if routed::symbol_editor(cx.wb.workspace, cx.model) => {
                let facts = check_facts(cx);
                run_active_symbol_pin_checks(cx.model, facts);
            }
            Self::CheckCellview => {
                let facts = check_facts(cx);
                design_checks::check_cellview(cx.model, cx.wb, facts);
            }
            Self::CheckDesign => {
                let facts = check_facts(cx);
                design_checks::check_design(cx.model, cx.wb, facts);
            }
            Self::NextViolation => navigation(cx).cycle_violation(1),
            Self::PreviousViolation => navigation(cx).cycle_violation(-1),
            // Off puts back the layer that was on before, the display
            // options' choice; with none to go back to, the values go and the
            // check marks stay.
            Self::AnnotateOperatingPoint => {
                toggle_annotation_layer(cx.state, SchematicAnnotationVisibility::OperatingPoint);
            }
            // On, the status bar says which instant the badges read.
            Self::AnnotateTransientVoltages => {
                if toggle_annotation_layer(
                    cx.state,
                    SchematicAnnotationVisibility::TransientVoltages,
                ) {
                    let status =
                        transient_annotation_status(cx.model, cx.peers.results().cursors().a);
                    cx.wb.prompt(status);
                }
            }
            // A symbol in front turns its own selected pins and shapes.
            Self::RotateSelection
            | Self::RotateSelectionCounterClockwise
            | Self::MirrorSelectionHorizontal
            | Self::MirrorSelectionVertical
                if routed::symbol_editor(cx.wb.workspace, cx.model) =>
            {
                let modal_open = cx.application_modal_open();
                edit_selected_symbol_items(
                    &mut cx.state.symbol,
                    cx.model,
                    cx.wb,
                    modal_open,
                    SymbolEditAction::Transform(symbol_transform(self)),
                );
            }
            // What floats under the pointer is what these act on: a copy, the
            // selection Move carries, or the part being placed.
            Self::RotateSelection
            | Self::RotateSelectionCounterClockwise
            | Self::MirrorSelectionHorizontal
            | Self::MirrorSelectionVertical => {
                take_hover_fallback(cx.state, cx.model);
                turn_what_floats_or_selection(
                    &mut crate::schematic::view::canvas_parts_in(cx),
                    selection_transform(self),
                );
            }
            Self::AlignMatchingPins => {
                lay_out_selection(cx, SelectionLayoutCommand::AlignMatchingPins)
            }
            Self::ArrangeNetLabels => {
                crate::workbench::app::dialogs::selection::commands::arrange_net_labels(
                    cx.model, cx.wb,
                );
            }
            Self::JoinCollinearWires => {
                join_collinear_wires_on_active_sheet(cx.model, cx.wb);
            }
            // A symbol in front arranges its own pins, shapes and labels.
            Self::SnapSelectionToGrid
            | Self::AlignSelectionLeft
            | Self::AlignSelectionCenter
            | Self::AlignSelectionRight
            | Self::AlignSelectionTop
            | Self::AlignSelectionMiddle
            | Self::AlignSelectionBottom
            | Self::DistributeSelectionHorizontal
            | Self::DistributeSelectionVertical
                if routed::symbol_editor(cx.wb.workspace, cx.model) =>
            {
                let action = layout_command(self)
                    .map_or(SymbolEditAction::SnapToGrid, SymbolEditAction::Layout);
                let modal_open = cx.application_modal_open();
                edit_selected_symbol_items(
                    &mut cx.state.symbol,
                    cx.model,
                    cx.wb,
                    modal_open,
                    action,
                );
            }
            Self::SnapSelectionToGrid => {
                let symbols = cx.model.schematic_symbol_context();
                run_snap_selection_to_grid(cx.model, cx.wb, &symbols);
            }
            Self::SnapToStandardValue => run_snap_to_standard_value(cx.model, cx.wb),
            Self::ResetLabelPosition => run_reset_label_position(cx.model, cx.wb),
            Self::SetStandardValueSeries(series) => {
                let workspace = &mut cx.model.workspace.content;
                if workspace.standard_value_series != series {
                    workspace.standard_value_series = series;
                    workspace.project_metadata_dirty = true;
                }
            }
            Self::AlignSelectionLeft
            | Self::AlignSelectionCenter
            | Self::AlignSelectionRight
            | Self::AlignSelectionTop
            | Self::AlignSelectionMiddle
            | Self::AlignSelectionBottom
            | Self::DistributeSelectionHorizontal
            | Self::DistributeSelectionVertical => {
                if let Some(command) = layout_command(self) {
                    lay_out_selection(cx, command);
                }
            }
            Self::SelectOfKind(kind) => {
                select_schematic_objects_of_kind(cx.model, cx.wb, kind);
            }
            Self::SelectionFilter(kind) => kind.flip(&mut cx.state.schematic_selection_filter),
            Self::SelectSame(criterion) => {
                run_select_same(cx.state, cx.model, cx.wb, criterion);
            }
            // Find comes forward holding the reference's find, read as
            // typed: the options that would read it otherwise are cleared.
            Self::FindSameInDesign => match find_same_query(cx.state, cx.model) {
                Ok(query) => {
                    cx.state.find_replace.restart_keeping_replace();
                    cx.wb.activate(Workspace::Design);
                    cx.wb.set_navigator_filter(query);
                    cx.wb.navigator_visible = true;
                    cx.wb.drawer = Some(Drawer::Navigator);
                    cx.state.show_navigator();
                    cx.wb.outbox.push(FocusNavigatorSearch);
                }
                Err(reason) => cx.wb.prompt_warning(format!("Nothing to find: {reason}.")),
            },
            // Several instances: the inspector edits what they share, with
            // its own editors and units, as KiCad's and Altium's Properties
            // panel edits a selection's common fields; bring it forward on
            // them.
            Self::ObjectProperties
                if shared_properties::shared_properties_available(
                    &cx.state.property_registry,
                    cx.model,
                ) =>
            {
                cx.wb.bring_inspector_forward();
                cx.state.reveal_shared_parameters = true;
            }
            Self::ObjectProperties => {
                open_selected_object_properties_in(
                    &mut cx.state.property_form_parts(),
                    cx.model,
                    cx.wb,
                );
            }
            // A symbol in front carries its own selection.
            Self::MoveSelection if routed::symbol_editor(cx.wb.workspace, cx.model) => {
                arm_symbol_move(&mut cx.state.symbol, cx.model, cx.wb);
            }
            Self::MoveSelection => {
                take_hover_fallback(cx.state, cx.model);
                arm_move_selection_in(
                    &mut cx.state.move_selection,
                    &mut cx.state.stretch_selection,
                    &mut cx.state.array_selection,
                    cx.model,
                );
            }
            // The handle under the pointer follows it until a click.
            // Said beside the pointer too: the handle is the one under it.
            Self::StretchSelection if routed::symbol_editor(cx.wb.workspace, cx.model) => {
                if !arm_stretch(&mut cx.state.symbol.editor) {
                    let refusal = "Stretch takes hold of the handle under the pointer: point at a \
                                   handle of a selected shape first.";
                    cx.wb.prompt_at_pointer(refusal);
                    cx.state.pointer_refusal = Some(refusal.to_owned());
                }
            }
            Self::StretchSelection => {
                take_hover_fallback(cx.state, cx.model);
                arm_stretch_selection_in(
                    &mut cx.state.stretch_selection,
                    &mut cx.state.move_selection,
                    &mut cx.state.array_selection,
                    cx.state.schematic_visibility.wire_routing,
                    cx.model,
                    cx.wb,
                );
            }
            Self::ArraySelection => open_array_selection_dialog_in(
                &mut cx.state.array_selection,
                &mut cx.state.move_selection,
                &mut cx.state.stretch_selection,
                cx.model,
            ),
            Self::SwapToRSpiceSymbols => {
                let selected = !cx.model.schematic.session.editor.selection.is_empty();
                let on_sheet = cx
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .map(|component| component.id)
                    .filter(|id| object_is_on_active_sheet(cx.model, *id))
                    .collect::<std::collections::HashSet<_>>();
                let swapped = cx
                    .model
                    .schematic
                    .swap_to_rspice_symbols(|id| on_sheet.contains(&id));
                let parts = if swapped == 1 { "part" } else { "parts" };
                cx.wb.prompt(match (swapped, selected) {
                    (0, _) => "No part here draws an imported symbol.".to_owned(),
                    (_, true) => format!("Swapped {swapped} selected {parts} to RSpice symbols."),
                    (_, false) => {
                        format!("Swapped {swapped} {parts} on this sheet to RSpice symbols.")
                    }
                });
            }
            // The operation reports its own outcome, including the name of any
            // terminal the master dropped, so no route composes a second
            // account of what happened.
            Self::UpdateInstanceInterface => {
                let outcome = cx.model.update_selected_instance_interface();
                let _ = cx.wb.report(outcome);
            }
            Self::UpdateAllInstanceInterfaces => {
                let outcome = cx.model.update_all_instance_interfaces();
                let _ = cx.wb.report(outcome);
            }
            Self::HighlightNet => {
                let highlighting = cx.state.schematic_visibility.net_highlighting;
                let outcome = highlight_selected_net(cx.model, highlighting);
                let _ = cx.wb.report(outcome);
            }
            Self::SymbolPinTool
            | Self::SymbolPolylineTool
            | Self::SymbolRectangleTool
            | Self::SymbolCircleTool
            | Self::SymbolArcTool
            | Self::SymbolPolygonTool
            | Self::SymbolTextTool => {
                activate_symbol_tool(&mut cx.state.symbol, cx.model, symbol_tool(self));
            }
            Self::SymbolUpdatePinsFromContract => {
                let updated =
                    update_active_symbol_pins_from_contract(&mut cx.state.symbol, cx.model, cx.wb);
                let _ = cx.wb.report(updated);
            }
            Self::SymbolCreateSchematicPins => {
                let (snap, routing) = (&cx.state.schematic_snap, cx.state.schematic_routing_mode);
                let created = create_schematic_pins_from_active_symbol(cx.model, |model| {
                    new_schematic_document(model, snap, routing)
                });
                let _ = cx.wb.report(created);
            }
            Self::SymbolSnapToGrid => {
                let snap = &mut cx.state.symbol.editor.snap_to_grid;
                *snap = !*snap;
            }
            Self::SymbolGridSpacing(spacing) => cx.state.symbol.editor.grid_spacing = spacing,
            Self::EditSymbolInPlace => {
                navigation(cx).edit_selected_symbol_in_place();
            }
            Self::ExitSymbolInPlace => {
                navigation(cx).request_symbol_in_place_exit(SymbolInPlaceExit::Parent);
            }
        }
    }
}

/// Descend into what the one selected instance is an instance of. A
/// schematic or Verilog-A master opens as its view; a subcircuit has no
/// drawing, so its text opens to read.
fn descend_direct(cx: &mut Cx<'_, DesignFeature>) {
    if selected_hierarchy_master(cx.model).is_none()
        && selected_instance_veriloga_source(cx.model).is_none()
        && let Some(instance) = subcircuit_source::selected_instance_subcircuit(cx.model)
    {
        navigation(cx).open_subcircuit_text(instance);
        return;
    }
    navigation(cx).open_selected_instance_master();
}

/// What moving the canvas to another view or occurrence reads and writes,
/// lent from the feature's context.
fn navigation<'a>(cx: &'a mut Cx<'_, DesignFeature>) -> NavigationParts<'a> {
    cx.state.navigation_parts(cx.model, cx.wb, cx.runs)
}

/// The stimuli a library command acts on: those the list selects, else the
/// open one.
fn chosen_stimuli(cx: &Cx<'_, DesignFeature>) -> Vec<StimulusId> {
    stimulus::chosen_stimuli(
        cx.state.selected_stimulus_definition.as_deref(),
        &cx.state.stimulus_browser,
        cx.model,
    )
}

/// Bring the Stimulus Library to the front, so a verb of the library asked
/// for from elsewhere acts where its result shows.
fn into_library(wb: &mut WorkbenchSession) {
    if wb.workspace != Workspace::Stimulus {
        wb.activate(Workspace::Stimulus);
    }
}

/// What a verb on the chosen stimulus asks for while none is chosen: inside
/// the library the list is in front; elsewhere the reader is told where.
const fn choose_a_stimulus(workspace: Workspace) -> &'static str {
    if matches!(workspace, Workspace::Stimulus) {
        "select a stimulus"
    } else {
        "select a stimulus in the Stimulus Library"
    }
}

/// Why a verb on the selected sources cannot act now: it needs the schematic
/// they are drawn on in front, then whatever the sources themselves lack.
fn source_verb_refusal(
    verb: SourceVerb,
    schematic: bool,
    model: &crate::workbench::app_state::Model,
) -> Option<&'static str> {
    if !schematic {
        return Some(SourceVerbRefusal::NoDrawing.reason());
    }
    on_source::refusal(verb, model).map(SourceVerbRefusal::reason)
}

/// Take a verb on the selected sources; what it says, or why it could not
/// act, goes to the status line.
fn take_source_verb(cx: &mut Cx<'_, DesignFeature>, verb: SourceVerb) {
    let outcome = on_source::take(
        verb,
        &mut cx.state.stimulus_link,
        &mut cx.state.selected_stimulus_definition,
        cx.model,
        cx.wb,
    );
    match outcome {
        Ok(Some(line)) => stimulus::report(cx.model, cx.wb, line),
        Err(refusal) => on_source::say_refusal(cx.model, cx.wb, verb, refusal),
        Ok(None) => {}
    }
}

/// The slots' facts a check reads and publishes against: the runs', as the
/// session's own are.
fn check_facts(cx: &Cx<'_, DesignFeature>) -> SlotFacts {
    cx.runs.slot_facts()
}

/// Whether a check's results stand against the view in front: the symbol's
/// pin findings, or the schematic's rule results or check receipt.
fn check_results_stand(reads: &Reads<'_, DesignFeature>) -> bool {
    if routed::symbol_editor(reads.wb.workspace, reads.model) {
        return active_symbol_pin_finding_count(reads.model).is_some();
    }
    reads.model.design_checks.drc_results.is_some() || {
        let facts = reads.runs.slot_facts();
        reads
            .model
            .active_design_check_status(facts)
            .last_receipt()
            .is_some()
    }
}

/// Why the finding tour has nowhere to go, or `None` when it has: a pin
/// finding against the symbol in front, or a finding the drawing shows.
fn violation_tour_refusal(reads: &Reads<'_, DesignFeature>) -> Option<&'static str> {
    if routed::symbol_editor(reads.wb.workspace, reads.model) {
        return active_symbol_pin_finding_count(reads.model)
            .is_none_or(|findings| findings == 0)
            .then_some("the last check found no violations");
    }
    // The tour walks the findings the drawing shows, which the live pass
    // states again after each edit as well as an explicit check, so it keeps
    // going after a fix as KiCad's and Virtuoso's marker tours do.
    let checks = &reads.model.design_checks;
    let Some(result) = &checks.drc_results else {
        return Some("no check has run");
    };
    if checks.drc_checked_version != reads.model.schematic.topology_version() {
        return Some("check again: the drawing changed");
    }
    if result.violations().is_empty() {
        return Some("the last check found no violations");
    }
    (!result.violations().iter().any(|violation| {
        crate::schematic::view::violations::location_anchor(reads.model, &violation.location)
            .is_some()
    }))
    .then_some("no finding has a place on the canvas; Problems lists them")
}

/// Turn the annotation `layer` on, remembering the layer it replaces, or off,
/// putting that layer back. Returns whether it is now on.
fn toggle_annotation_layer(state: &mut DesignState, layer: SchematicAnnotationVisibility) -> bool {
    let annotations = &mut state.schematic_visibility.annotations;
    if *annotations == layer {
        *annotations = state
            .annotations_before_toggle
            .take()
            .filter(|before| *before != layer)
            .unwrap_or(SchematicAnnotationVisibility::ViolationsOnly);
        false
    } else {
        state.annotations_before_toggle = Some(*annotations);
        *annotations = layer;
        true
    }
}

/// Arm `tool` on the schematic, as every placement that is a tool does.
fn arm_tool(cx: &mut Cx<'_, DesignFeature>, tool: Tool) {
    arm_schematic_tool(
        &mut cx.state.move_selection,
        &mut cx.state.stretch_selection,
        &mut cx.state.array_selection,
        cx.model,
        cx.wb,
        tool,
    );
}

/// Why the symbol in front takes no edit, in the words of what holds it
/// read-only; `None` when it takes them.
fn symbol_edit_refusal(reads: &Reads<'_, DesignFeature>) -> Option<&'static str> {
    use crate::workbench::app::schematic::edit_authority::ReadOnlyCause;
    if !routed::symbol_editor(reads.wb.workspace, reads.model) {
        return Some("open a symbol");
    }
    Some(match reads.model.active_view_read_only_cause()? {
        ReadOnlyCause::Project => "safe mode opened the project read-only",
        ReadOnlyCause::HierarchyReference => "the symbol is open as a read-only reference",
        ReadOnlyCause::LockedElsewhere => "another session is editing the library",
        ReadOnlyCause::ChangedOnDisk => "the cell changed on disk since it was opened here",
        ReadOnlyCause::FileMarkedReadOnly => "the cell's file is marked read-only",
        ReadOnlyCause::FileNotWritable => "you have no right to write the cell's file",
        ReadOnlyCause::ReadOnlyLibrary => "the library is read-only",
        ReadOnlyCause::LiveSession => "this is the project of the live session\u{2019}s host",
    })
}

/// The tool a symbol canvas tool command arms.
fn symbol_tool(command: DesignCommand) -> SymbolTool {
    match command {
        DesignCommand::SymbolPolylineTool => SymbolTool::Line,
        DesignCommand::SymbolRectangleTool => SymbolTool::Rectangle,
        DesignCommand::SymbolCircleTool => SymbolTool::Circle,
        DesignCommand::SymbolArcTool => SymbolTool::Arc,
        DesignCommand::SymbolPolygonTool => SymbolTool::Polygon,
        DesignCommand::SymbolTextTool => SymbolTool::Text,
        _ => SymbolTool::PlacePin,
    }
}

/// Why nothing that is selected can be edited on the drawing in front.
fn read_only_reason(model: &crate::workbench::app_state::Model) -> &'static str {
    (model.held_by_somebody_else()).map_or("the active schematic is read-only", |says| {
        kept_sentence(&says)
    })
}

/// Whether a schematic or testbench is in front in the Design workspace. A
/// project opened from a deck that has no schematic drawn has none: the page
/// says so, and the drawing it keeps underneath is not one to edit.
fn schematic_editor(reads: &Reads<'_, DesignFeature>) -> bool {
    reads.wb.workspace == Workspace::Design
        && matches!(
            reads.model.workspace.content.active_view_type(),
            Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench)
        )
        && !reads.model.is_netlist_first_without_schematic()
}

/// With nothing selected and nothing floating, the object the pointer rests
/// on over the canvas: Move, Stretch, the turns and flips and Delete act on
/// it, as KiCad's keys do, rather than asking for a click first.
pub(crate) fn hover_fallback(
    state: &DesignState,
    model: &crate::workbench::app_state::Model,
) -> Option<PointerTarget> {
    // The canvas reports what it rests on only while it draws, so a symbol
    // or a Verilog-A view in front has none.
    let schematic_in_front = matches!(
        model.workspace.content.active_view_type(),
        Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench)
    );
    let schematic = &model.schematic;
    if schematic_in_front
        && schematic.session.editor.selection.is_empty()
        && !something_floats(state, schematic)
    {
        state.canvas_hover_target
    } else {
        None
    }
}

/// Select what [`hover_fallback`] names, as a click on it would, so the
/// command that follows acts on it and shows what it acted on.
pub(crate) fn take_hover_fallback(
    state: &DesignState,
    model: &mut crate::workbench::app_state::Model,
) {
    if let Some(target) = hover_fallback(state, model) {
        select_pointer_target(
            &mut model.schematic.session.editor,
            Some(target),
            false,
            false,
        );
    }
}

/// What a turn or flip does to the schematic's selection.
fn selection_transform(command: DesignCommand) -> SelectionTransform {
    match command {
        DesignCommand::RotateSelectionCounterClockwise => {
            SelectionTransform::RotateCounterClockwise
        }
        DesignCommand::MirrorSelectionHorizontal => SelectionTransform::MirrorHorizontal,
        DesignCommand::MirrorSelectionVertical => SelectionTransform::MirrorVertical,
        _ => SelectionTransform::RotateClockwise,
    }
}

/// What a turn or flip does to a symbol's selected pins and shapes.
fn symbol_transform(command: DesignCommand) -> SymbolTransform {
    match command {
        DesignCommand::RotateSelectionCounterClockwise => SymbolTransform::RotateCounterClockwise,
        DesignCommand::MirrorSelectionHorizontal => SymbolTransform::MirrorHorizontal,
        DesignCommand::MirrorSelectionVertical => SymbolTransform::MirrorVertical,
        _ => SymbolTransform::Rotate,
    }
}

/// The selection layout an alignment or a distribution asks for.
fn layout_command(command: DesignCommand) -> Option<SelectionLayoutCommand> {
    use SelectionLayoutCommand as Layout;
    Some(match command {
        DesignCommand::AlignSelectionLeft => Layout::AlignLeft,
        DesignCommand::AlignSelectionCenter => Layout::AlignCenter,
        DesignCommand::AlignSelectionRight => Layout::AlignRight,
        DesignCommand::AlignSelectionTop => Layout::AlignTop,
        DesignCommand::AlignSelectionMiddle => Layout::AlignMiddle,
        DesignCommand::AlignSelectionBottom => Layout::AlignBottom,
        DesignCommand::DistributeSelectionHorizontal => Layout::DistributeHorizontal,
        DesignCommand::DistributeSelectionVertical => Layout::DistributeVertical,
        _ => return None,
    })
}

/// Lay the selection out by `command`, saying so where it moved nothing or
/// could not be applied.
fn lay_out_selection(cx: &mut Cx<'_, DesignFeature>, command: SelectionLayoutCommand) {
    let symbols = cx.model.schematic_symbol_context();
    match apply_selection_layout(cx.model, cx.wb, &symbols, command) {
        // The moved selection is the answer to a completed layout.
        Ok(true) => {}
        Ok(false) => cx
            .wb
            .prompt(format!("{} produced no geometry change.", command.label())),
        Err(SelectionLayoutError::NetsChanged(change)) => {
            let refusal = cx.model.net_change_refusal(&symbols, change);
            cx.wb.prompt_warning(refusal);
        }
        Err(error) => cx
            .wb
            .prompt_warning(format!("{} was not applied: {error}.", command.label())),
    }
}

/// The dialog steps the feature draws, under the keys the shell's dialog
/// order lists them by and in that order. Each is open while its form is.
const DIALOGS: &[FeatureDialog<DesignFeature>] = &[
    FeatureDialog {
        key: DialogKey("design.property"),
        is_open: |design| design.tabbed_property_dialog.open,
        render: DesignFeature::render_property_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.bus_tap"),
        is_open: |design| design.bus_tap.open,
        render: DesignFeature::render_bus_tap_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.net_label"),
        is_open: |design| design.net_label_placement.open,
        render: DesignFeature::render_net_label_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.grid_snap_routing"),
        is_open: |design| design.grid_snap_routing.open,
        render: DesignFeature::render_grid_snap_routing_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.schematic_visibility"),
        is_open: |design| design.schematic_visibility_dialog.open,
        render: DesignFeature::render_schematic_visibility_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.descend_hierarchy"),
        is_open: |design| design.descend_hierarchy.open,
        render: DesignFeature::render_descend_hierarchy_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.pin_port"),
        is_open: |design| design.pin_port.open,
        render: DesignFeature::render_pin_port_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.design_note"),
        is_open: |design| design.design_note.open,
        render: DesignFeature::render_design_note_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.array_selection"),
        is_open: |design| design.array_selection.open,
        render: DesignFeature::render_array_selection_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.subcircuit_source"),
        is_open: |design| design.subcircuit_source.open,
        render: DesignFeature::render_subcircuit_source_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.replace_instance"),
        is_open: |design| design.replace_instance.open,
        render: DesignFeature::render_replace_instance_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.stimulus_link"),
        is_open: |design| design.stimulus_link.open,
        render: DesignFeature::render_stimulus_link_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.stimulus_exchange"),
        is_open: |design| design.stimulus_exchange.open,
        render: DesignFeature::render_stimulus_exchange_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.create_hierarchy"),
        is_open: |design| design.create_hierarchy.open,
        render: DesignFeature::render_create_hierarchy_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.selection_bulk_edit"),
        is_open: |design| design.selection_bulk_edit.open,
        render: DesignFeature::render_selection_bulk_edit_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.subcircuit_symbol"),
        is_open: |design| design.subcircuit_symbol.open,
        render: DesignFeature::render_subcircuit_symbol_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.symbol_definition"),
        is_open: |design| design.symbol_import.open,
        render: DesignFeature::render_symbol_definition_dialogs,
    },
    FeatureDialog {
        key: DialogKey("design.rule_setup"),
        is_open: |design| design.rule_setup.open,
        render: DesignFeature::render_rule_setup_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.object_properties"),
        is_open: |design| design.object_properties.open,
        render: DesignFeature::render_object_properties_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.rename_selection"),
        is_open: |design| design.rename_selection.open,
        render: DesignFeature::render_rename_selection_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.cell_parameters"),
        is_open: |design| design.cell_parameters.open,
        render: DesignFeature::render_cell_parameters_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.renumber_parts"),
        is_open: |design| design.renumber_parts.open,
        render: DesignFeature::render_renumber_dialog,
    },
    FeatureDialog {
        key: DialogKey("design.cleanup"),
        is_open: |design| design.cleanup.open,
        render: |cx, ctx| cx.state.cleanup.render(cx.model, cx.wb, ctx),
    },
    FeatureDialog {
        key: DialogKey("design.selection_model"),
        is_open: |design| design.selection_model.picker.open,
        render: DesignFeature::render_selection_model_browser,
    },
];

/// How each of the feature's dialogs holds the workbench while it is open,
/// as the shell's dialog order lists it: the property form holds the
/// application modal, the descent chooser is drawn beside the canvas, and
/// every other dialog holds the dialog gate.
pub fn dialog_modality(key: DialogKey) -> Modality {
    match key.0 {
        "design.property" => Modality::Application,
        "design.descend_hierarchy" => Modality::Modeless,
        _ => Modality::Dialog,
    }
}

/// Whether one of the feature's own dialogs is open in `design` that holds
/// the application modal or, with `dialog_gate`, the dialog gate.
pub(crate) fn own_modal_dialog_open(design: &DesignState, dialog_gate: bool) -> bool {
    DIALOGS.iter().any(|dialog| {
        let counts = match dialog_modality(dialog.key) {
            Modality::Dialog => true,
            Modality::Application => !dialog_gate,
            Modality::Modeless | Modality::None => false,
        };
        counts && (dialog.is_open)(design)
    })
}

/// What the source feature's Verilog-A page asks of design once its
/// interface strip's press has done the source feature's part.
impl DesignFeature {
    /// Open the symbol Update symbol updated in the symbol editor, where it
    /// is finished by hand, with the pins it gained selected, ready to be
    /// placed.
    pub fn open_updated_veriloga_symbol(
        cx: &mut Cx<'_, Self>,
        symbol: Option<CellViewRef>,
        pins: Vec<String>,
    ) {
        navigation(cx).open_symbol_with_pins_selected(symbol, pins);
    }

    /// Switch to the schematic and arm a part placed from the Models page
    /// there, as the shelf arms it.
    pub fn place_part(cx: &mut Cx<'_, Self>, placement: PartPlacement) {
        match schematic_to_place_on(cx.model) {
            Some(target) => navigation(cx).arm_part_in_schematic(target, placement),
            None => cx.wb.prompt_warning("Open a schematic to place this part."),
        }
    }

    /// Switch to the schematic Place in <schematic> names and arm the
    /// Verilog-A device there, as the shelf arms a cell. The canvas takes
    /// the keyboard, as the shelf leaves it, whether the toolbar, a menu or
    /// the command palette ran Place, so R, M and Esc work before the
    /// pointer reaches the sheet. No status line: the armed cursor is the
    /// answer, and a sentence about it outlives the arm.
    pub fn place_veriloga_device(
        cx: &mut Cx<'_, Self>,
        target: CellViewRef,
        binding: LibraryCellInstance,
    ) {
        navigation(cx).arm_cell_in_schematic(target.clone(), binding);
        cx.state.canvas_takes_keyboard = cx.model.workspace.content.active_view == target;
    }
}

/// What the shell's drains hand design once a call has returned, each
/// written as the part that raised it once wrote the design slot in place.
impl DesignFeature {
    /// Open Cell parameters on the cell in front, as its sheet's and its
    /// symbol's inspector ask.
    pub fn edit_cell_parameters(cx: &mut Cx<'_, Self>) {
        cell_parameters::open_cell_parameters(&mut cx.state.cell_parameters, cx.model, cx.wb);
    }

    /// Snap what the schematic's new grid leaves off it, as a changed grid
    /// asks.
    pub fn follow_schematic_grid(cx: &mut Cx<'_, Self>) {
        cx.state.follow_schematic_grid(cx.model);
    }

    /// Open Choose model… over the selected parts, where they are all of one
    /// kind, as the missing-model finding's Choose model… asks once it has
    /// selected them.
    pub fn choose_model_for_selection(
        state: &mut DesignState,
        model: &crate::workbench::app_state::Model,
    ) {
        let selection = &model.schematic.session.editor.selection;
        let parts = model
            .schematic
            .document()
            .components
            .iter()
            .filter(|component| selection.has_component(component.id))
            .cloned()
            .collect::<Vec<_>>();
        if parts.iter().any(|part| part.kind != parts[0].kind) {
            return;
        }
        let parts = parts.iter().collect::<Vec<_>>();
        shared_properties::open_choose_model_for(&mut state.selection_model, model, &parts);
    }

    /// Open Choose model… over components in whichever cell views they are
    /// drawn, as the Models page's Replace with… asks.
    pub fn replace_model(cx: &mut Cx<'_, Self>, request: &ReplaceModel) {
        if crate::workbench::app::actions::workspace::commit_pending_inspector_edit(cx.model, cx.wb)
        {
            shared_properties::open_choose_model_across(
                &mut cx.state.selection_model,
                cx.model,
                &request.users,
            );
        }
    }

    /// Show the net or part the saved output `name` reads on the drawing.
    pub fn show_saved_output(cx: &mut Cx<'_, Self>, name: &str, expression: &str) {
        saved_output::show_saved_output(cx, name, expression);
    }

    /// Select stimulus definition `name` in the Stimulus Library and bring
    /// its workspace forward.
    pub fn show_stimulus_definition(cx: &mut Cx<'_, Self>, name: &str) {
        stimulus_link::show_stimulus_definition(
            &mut cx.state.selected_stimulus_definition,
            cx.wb,
            name,
        );
    }

    /// Make a trace of a run a stimulus, as Results asked, and show it in
    /// the Stimulus Library.
    pub fn save_trace_as_stimulus(cx: &mut Cx<'_, Self>, request: SaveTraceAsStimulus) {
        let SaveTraceAsStimulus {
            name,
            current,
            table,
        } = request;
        match stimulus::exchange::stimulus_from_trace(cx.model, &name, current, table) {
            Ok(name) => stimulus_link::show_stimulus_definition(
                &mut cx.state.selected_stimulus_definition,
                cx.wb,
                &name,
            ),
            // Storing the table or publishing the stimulus failed, which
            // only the save finds.
            Err(refusal) => cx
                .model
                .report_failure("Trace not saved as a stimulus", refusal),
        }
    }

    /// Show `annotations` on the schematic, as a result viewer that locates
    /// something on it asks.
    pub fn show_schematic_annotations(
        cx: &mut Cx<'_, Self>,
        annotations: SchematicAnnotationVisibility,
    ) {
        cx.state.schematic_visibility.annotations = annotations;
    }
}

/// What the feature's own dialogs hand over, carried out in its context
/// straight after the dialog's step draws, as each dialog once did in place.
impl DesignFeature {
    /// Close Descend into hierarchy and descend as its checked `choice`
    /// says.
    pub fn descend(cx: &mut Cx<'_, Self>, choice: DescendHierarchy) {
        cx.state.descend_hierarchy.close();
        descend::answer_descend_hierarchy(navigation(cx), choice);
    }

    /// Create the hierarchy Create hierarchy describes, or hold on the
    /// dialog why it cannot.
    pub fn create_hierarchy(cx: &mut Cx<'_, Self>) {
        let design = &mut *cx.state;
        match commit_create_hierarchy(
            &mut design.create_hierarchy,
            &mut design.symbol,
            cx.model,
            cx.wb,
        ) {
            Ok(summary) => cx.wb.prompt(summary),
            Err(error) => design.create_hierarchy.validation_error = Some(error),
        }
    }
}

/// The feature's dialog steps, each over the parts of the design slot it
/// owns.
impl DesignFeature {
    /// Place bus tap.
    fn render_bus_tap_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        placement::bus_tap::render_bus_tap_dialog(&mut cx.state.bus_tap, cx.model, ctx);
    }

    /// Net label, or the off-sheet connector form.
    fn render_net_label_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        placement::net_label::render_net_label_dialog(
            &mut cx.state.net_label_placement,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Create pins.
    fn render_pin_port_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        placement::pin_port::render_pin_port_dialog(&mut cx.state.pin_port, cx.model, ctx);
    }

    /// Place text or design note.
    fn render_design_note_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        placement::design_note::render_design_note_dialog(&mut cx.state.design_note, cx.model, ctx);
    }

    /// Create array.
    fn render_array_selection_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        array::render_array_selection_dialog(&mut cx.state.array_selection, cx.model, ctx);
    }

    /// Object properties.
    fn render_object_properties_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        object_properties::render_object_properties_dialog(
            &mut cx.state.object_properties,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Rename.
    fn render_rename_selection_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        rename::render_rename_selection_dialog(
            &mut cx.state.rename_selection,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Cell parameters.
    fn render_cell_parameters_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        cell_parameters::render_cell_parameters_dialog(
            &mut cx.state.cell_parameters,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Renumber parts.
    fn render_renumber_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        renumber::render_renumber_dialog(&mut cx.state.renumber_parts, cx.model, cx.wb, ctx);
    }

    /// Choose model…, over the parts it was opened for.
    fn render_selection_model_browser(cx: &mut Cx<'_, Self>, ctx: &Context) {
        shared_properties::render_selection_model_browser(
            &mut cx.state.selection_model,
            &cx.state.property_registry,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Grid, snap and wire routing.
    fn render_grid_snap_routing_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        cx.state
            .render_grid_snap_routing_dialog(cx.model, cx.wb, ctx);
    }

    /// Display options.
    fn render_schematic_visibility_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        cx.state
            .render_schematic_visibility_dialog(cx.model, cx.wb, ctx);
    }

    /// Descend into hierarchy. A checked choice goes to the shell, which
    /// answers it straight after the dialog's step draws.
    fn render_descend_hierarchy_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        descend::render_descend_hierarchy_dialog(
            &mut cx.state.descend_hierarchy,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Import LTspice symbol.
    fn render_symbol_definition_dialogs(cx: &mut Cx<'_, Self>, ctx: &Context) {
        symbol_definition::render_symbol_definition_dialogs(
            &mut cx.state.symbol_import,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Design rule setup. A new deck changes what blocks a run, so an applied
    /// one drops the run prepared under the old deck with its preflight.
    fn render_rule_setup_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        if rule_setup::render_rule_setup_dialog(&mut cx.state.rule_setup, cx.model, cx.runs, ctx) {
            rspice_app_runs::workbench::preflight::invalidate(
                &mut cx.runs.preflight,
                cx.handles.run_controller,
            );
        }
    }

    /// Bulk edit, over its draft and the saved filters.
    fn render_selection_bulk_edit_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        bulk_edit::render_selection_bulk_edit_dialog(
            &mut cx.state.selection_bulk_edit,
            &mut cx.state.schematic_bulk_edit_filters,
            cx.model,
            cx.wb,
            &cx.state.property_registry,
            ctx,
        );
    }

    /// Stimuli brought in from a file, another project or a paste, and
    /// written out to a file. What came in is shown in the Stimulus Library;
    /// a paste whose clash question was answered floats.
    fn render_stimulus_exchange_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        let design = &mut *cx.state;
        match stimulus_exchange::render(&mut design.stimulus_exchange, cx.model, cx.wb, ctx) {
            stimulus_exchange::Outcome::Nothing => {}
            stimulus_exchange::Outcome::Brought(name) => stimulus_link::show_stimulus_definition(
                &mut design.selected_stimulus_definition,
                cx.wb,
                &name,
            ),
            stimulus_exchange::Outcome::Paste { anchor, bringing } => {
                let floated = crate::workbench::app::dialogs::selection::commands::paste_bringing(
                    design.floating_copy_parts(),
                    cx.model,
                    cx.wb,
                    anchor,
                    bringing,
                );
                if let Err(reason) = floated {
                    cx.model.report_failure("Nothing pasted", reason);
                }
            }
        }
    }

    /// Make a placed source follow a stimulus, or save its waveform as one,
    /// over the stimulus the Stimulus Library selects.
    fn render_stimulus_link_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        stimulus_link::render_stimulus_link_dialog(
            &mut cx.state.stimulus_link,
            &mut cx.state.selected_stimulus_definition,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// Symbol for subcircuit, over its draft. A created symbol is placed on
    /// the drawing it was started from, or its view opens.
    fn render_subcircuit_symbol_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        subcircuit_symbol::render_subcircuit_symbol_dialog(
            &mut cx.state.subcircuit_symbol,
            cx.model,
            cx.wb,
            ctx,
        );
    }

    /// The schematic component editor, over its draft, the property sheets
    /// and the stimulus link it hands an instance to. Make local copy asks
    /// for the editor to reopen on the values the instance now holds.
    fn render_property_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        PropertyDialog {
            dialog: &mut cx.state.tabbed_property_dialog,
            registry: &mut cx.state.property_registry,
            stimulus_link: &mut cx.state.stimulus_link,
            selected_stimulus_definition: &mut cx.state.selected_stimulus_definition,
            model: cx.model,
            workbench: cx.wb,
        }
        .render_property_dialog(ctx);
    }

    /// Create hierarchy, over its draft and the model it checks the draft
    /// against. A checked extraction goes to the shell.
    fn render_create_hierarchy_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        CreateHierarchy {
            dialog: &mut cx.state.create_hierarchy,
            model: cx.model,
            workbench: cx.wb,
        }
        .render_create_hierarchy_dialog(ctx);
    }

    /// The text of the subcircuit an instance stands on.
    fn render_subcircuit_source_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        subcircuit_source::render_subcircuit_source_dialog(&mut cx.state.subcircuit_source, ctx);
    }

    /// Replace instance, over its draft, the property sheets its catalog reads,
    /// the model and the session.
    fn render_replace_instance_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        ReplaceInstance {
            dialog: &mut cx.state.replace_instance,
            registry: &cx.state.property_registry,
            model: cx.model,
            workbench: cx.wb,
        }
        .render_replace_instance_dialog(ctx);
    }
}
