//! The design feature's dialogs and canvas transactions: placement, selection
//! edits, hierarchy, display options, rule setup and the symbol workflows; the
//! schematic and symbol editors' interaction session; the design panel, the
//! component chooser's filter and the Stimulus Library's readings.

use crate::state::{GridStyle, SchematicVisibilityPolicy};
use crate::ui::widgets::DialogChoice;
use crate::workbench::app::actions::workspace::{
    DesignHistoryParts, NavigationParts, SchematicRestoreParts, sync_active_schematic,
};
use crate::workbench::app::dialogs::grid_snap_routing::{self, GridSnapRoutingCommitError};
use crate::workbench::app::dialogs::visibility_options::{self, SchematicVisibilityRecovery};
use crate::workbench::app::{
    FloatingCopyParts, PropertyFormParts, SelectionBulkEditDialogState,
    SubcircuitSymbolDialogState, SymbolImportDialogState,
};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::{CanvasGesturePort, DesignPort};
use crate::workbench::state::WorkbenchSession;
use rspice_app_runs::workbench::slots::runs::RunsState;
use serde::{Deserialize, Serialize};

/// The two Design navigator tabs specified by the workbench mockup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DesignPanel {
    #[default]
    Navigator,
    ComponentShelf,
}

/// What the design feature keeps open between frames.
#[derive(Debug, Clone, Default)]
pub struct DesignState {
    /// Validated configuration transaction for Place bus tap.
    pub bus_tap: crate::workbench::app::dialogs::placement::bus_tap::BusTapDialogState,

    /// Snapped, typed net-label placement transaction.
    pub net_label_placement:
        crate::workbench::app::dialogs::placement::net_label::NetLabelPlacementDialogState,

    /// Display options: device-local schematic visibility and drawing-sheet
    /// layers, neither of which modifies project-owned design data.
    pub schematic_visibility_dialog:
        crate::workbench::app::dialogs::visibility_options::SchematicVisibilityDialogState,

    /// Transactional grid display, exact snapping, and conductor-routing
    /// configuration.
    pub grid_snap_routing:
        crate::workbench::app::dialogs::grid_snap_routing::GridSnapRoutingDialogState,

    /// Explicit menu-owned hierarchy edit-context transaction.
    pub descend_hierarchy:
        crate::workbench::app::dialogs::hierarchy::descend::DescendHierarchyDialogState,

    /// Typed interface-port placement transaction.
    pub pin_port: crate::workbench::app::dialogs::placement::pin_port::PinPortDialogState,

    /// Non-electrical typed design-note placement transaction.
    pub design_note: crate::workbench::app::dialogs::placement::design_note::DesignNoteDialogState,

    /// Connectivity-aware selected-object movement transaction.
    pub move_selection:
        crate::workbench::app::dialogs::selection::move_selection::MoveSelectionDialogState,

    /// A Paste or Duplicate following the pointer until a click places it.
    pub floating_paste:
        Option<crate::workbench::app::dialogs::selection::commands::floating::FloatingPaste>,

    /// Anchor-preserving conductor/documentation stretch transaction.
    pub stretch_selection:
        crate::workbench::app::dialogs::selection::stretch::StretchSelectionDialogState,

    /// Named linear, rectangular, or radial documentation array transaction.
    pub array_selection:
        Box<crate::workbench::app::dialogs::selection::array::ArraySelectionDialogState>,

    /// The text of the `.subckt` an instance stands on, read where Descend
    /// on that instance leads.
    pub subcircuit_source:
        crate::workbench::app::dialogs::hierarchy::subcircuit_source::SubcircuitSourceDialogState,

    /// Pin-, parameter-, model-, and netlist-compatible instance replacement.
    pub replace_instance:
        Box<crate::workbench::app::dialogs::replace_instance::ReplaceInstanceDialogState>,

    /// Making a placed source follow a stimulus, or saving its waveform as a
    /// new stimulus it then follows. Both directions are one transaction over
    /// one instance, so they are one session with two modes rather than two
    /// dialogs that would each have to state the same instance and the same
    /// line.
    pub stimulus_link: crate::workbench::app::dialogs::stimulus_link::StimulusLinkDialogState,

    /// Multi-document selected-instance extraction transaction.
    pub create_hierarchy:
        Box<crate::workbench::app::dialogs::hierarchy::create::CreateHierarchyDialogState>,

    /// The project's design-rule deck.
    pub rule_setup: crate::workbench::app::dialogs::rule_setup::RuleSetupDialogState,

    /// Filtered selection query and atomic active-owner property transaction.
    pub selection_bulk_edit: Box<SelectionBulkEditDialogState>,

    /// Atomic source-, pin-, graphic-, and generated-view symbol transaction.
    pub subcircuit_symbol: SubcircuitSymbolDialogState,

    /// Validated RSpice/SVG/EDIF symbol import transaction.
    pub symbol_import: SymbolImportDialogState,

    /// Generic typed properties transaction for non-component schematic
    /// objects selected by Edit, Q, double-click, or the context menu.
    pub object_properties:
        crate::workbench::app::dialogs::object_properties::ObjectPropertiesDialogState,

    /// Stable-identity rename transaction for one component, label, logical
    /// named net, or declared bus selected in the active schematic.
    pub rename_selection:
        crate::workbench::app::dialogs::selection::rename::RenameSelectionDialogState,

    /// Cell parameters: the list as typed, until Save declares it.
    pub cell_parameters: crate::workbench::app::dialogs::cell_parameters::CellParametersState,

    /// Renumber parts: the scope, the order and the parts that keep their
    /// names.
    pub renumber_parts: crate::workbench::app::dialogs::renumber::RenumberDialogState,

    pub cleanup: crate::workbench::app::dialogs::cleanup::CleanupDialogState,

    /// Stimuli imported, exported, copied from another project or brought
    /// by a paste, and the clash question they ask.
    pub stimulus_exchange: crate::workbench::app::dialogs::stimulus_exchange::StimulusExchangeState,

    /// The Navigator: the list it shows, how tall its design tree stands and
    /// what it last drew.
    pub navigator: crate::workbench::design::navigator::NavigatorState,

    /// The inspector's panel over several selected instances, as last
    /// derived.
    pub kept_selection: crate::workbench::design::inspector::kept_selection::KeptSelection,

    /// Find over the whole design, and its Replace row.
    pub find_replace: crate::workbench::app::dialogs::find_replace::FindState,

    /// A one-frame request that the inspector's panel for several selected
    /// instances bring its Parameters section into view, with the caret in
    /// its first field, the next time it shows.
    pub reveal_shared_parameters: bool,

    /// Choose model…, opened for one part or for several selected parts of
    /// one kind, which gives them all the model chosen there.
    pub selection_model:
        crate::workbench::app::dialogs::selection::shared_properties::SelectionModelState,

    /// Schematic-space cursor position, reported by the canvas each frame the
    /// pointer hovers it; consumed by the status bar.
    pub canvas_hover: Option<(f64, f64)>,
    /// Schematic-space center of the visible canvas, reported each frame the
    /// canvas renders; paste targets fall back to it when the cursor is not
    /// over the canvas (menu-driven paste).
    pub canvas_view_center: Option<(f64, f64)>,
    /// The size of the canvas that shows the drawing, in points, reported
    /// each frame it renders.
    pub canvas_size: Option<(f32, f32)>,
    /// The object the pointer rests on over the schematic canvas with the
    /// Select tool, reported each frame the canvas renders. With nothing
    /// selected, Move, Stretch, Rotate, Mirror and Delete act on it.
    pub canvas_hover_target: Option<rspice_schematic_editor::view::pointer_target::PointerTarget>,
    /// Why a click or a key on the schematic or symbol canvas did nothing,
    /// waiting to be said beside the pointer the next time the canvas draws.
    pub pointer_refusal: Option<String>,
    /// The height the armed tool's options strip takes from the top of the
    /// canvas this frame, none without one. The canvas counts the band as its
    /// own, since the strip holds the drawing still for it.
    pub tool_strip_height: f32,
    /// Canvas grid style (dots / lines / off).
    pub grid: GridStyle,
    /// Last non-Off display style retained for backward-compatible session
    /// restoration. The current `G` command cycles dots, lines, and off.
    pub grid_restore_style: GridStyle,
    /// Schematic editor selection classes. This is restored with the UI
    /// session but never written into project-owned schematic data.
    pub schematic_selection_filter: crate::state::SchematicSelectionFilter,
    /// What Copy and Cut last took from a schematic. It belongs to the app,
    /// not to one cell view's editor, so a copy made in one cell view pastes
    /// into another. Never persisted: a session restored later must not
    /// reopen with design objects nobody committed to a drawing.
    pub schematic_clipboard: rspice_design::schematic::clipboard::ClipboardData,
    /// Active and named filters for exact schematic bulk-edit queries.
    pub schematic_bulk_edit_filters:
        crate::workbench::app::dialogs::selection::bulk_filter::SelectionBulkFilterSession,
    /// Device-local schematic display policy. Presentation choices are
    /// restored with the session and are never written to project data.
    pub schematic_visibility: SchematicVisibilityPolicy,
    /// The annotation layer that was on when Annotate operating point or
    /// Annotate transient was turned on, which turning it off puts back.
    pub annotations_before_toggle: Option<crate::state::SchematicAnnotationVisibility>,
    /// Optional drawing-sheet construction detail shown around the permanent
    /// authored paper boundary. Output inclusion remains independently owned
    /// by Print and Export.
    pub drawing_sheet_layers: crate::state::DrawingSheetLayerVisibility,
    /// Exact runtime snap-target configuration used by the Grid & snap
    /// popover. The document grid pitch remains project-owned.
    pub schematic_snap: crate::state::SnapEngine,
    /// Exact runtime conductor routing mode. This retains the horizontal- or
    /// vertical-first orthogonal preference that the display policy's
    /// user-facing three-way style intentionally abstracts.
    pub schematic_routing_mode: crate::state::WireRoutingMode,
    /// What Duplicate does with a terminal whose net keeps existing outside
    /// the copied set. Restored with the UI session; never project data.
    pub duplicate_external_nets: crate::state::DuplicateExternalNets,
    /// Last visibility-policy presentation snapshot for the active view.
    pub(crate) schematic_visibility_recovery:
        Option<crate::workbench::app::dialogs::visibility_options::SchematicVisibilityRecovery>,
    /// Device-local edge-triggered schematic selection synchronization.
    /// This is deliberately excluded from the session wire: source-map
    /// and retained-result highlights are presentation state, not project
    /// data or a durable preference value.
    pub schematic_cross_probe: crate::workbench::cross_probe::SchematicCrossProbeRuntime,
    /// Runtime state for the Schematic-family symbol editor surface.
    pub symbol: crate::workbench::app::actions::workspace::symbol_document::SymbolUiState,

    pub design_panel: DesignPanel,
    /// Which stimulus definition the library workspace is reading, by exact
    /// name. Runtime-only: a definition can be renamed or deleted by another
    /// session of the same project, and restoring a name that no longer
    /// resolves would open the workspace on a definition nobody can see.
    pub selected_stimulus_definition: Option<String>,
    /// What the Stimulus Library instrument is in the middle of: the field
    /// being typed, a delete waiting on its question, each stimulus's
    /// selected PWL point and the proof surface's cached evaluation. Every
    /// committed edit is in the project; this is runtime-only for the reason
    /// the selection is.
    pub stimulus_editor: crate::workbench::state::StimulusEditorState,
    /// How the library browser is looking at that library: the scope strip's
    /// slice, and the waveform each row draws. Runtime-only, because both are
    /// readings of the project rather than part of it.
    pub stimulus_browser: crate::workbench::docks::StimulusBrowserState,
    /// What each stimulus says as the project holds it, read once per change
    /// of it and shared by the list, the instrument and the Problems page.
    /// Runtime-only, as the browser is.
    pub stimulus_readings: crate::workbench::surfaces::stimulus::StimulusReadings,
    /// Files being imported into stimuli beside the window, in the order
    /// they were picked; each goes into its stimulus on the first frame
    /// after it is read.
    pub stimulus_imports: Vec<crate::workbench::app::actions::stimulus::StimulusImport>,
    /// What Copy in the library last took: the copied stimuli as a stimulus
    /// file's text. It belongs to the app, not to one project, so Paste
    /// brings them into another, as the schematic clipboard does. Never
    /// persisted.
    pub stimulus_clipboard: Option<String>,
    /// A Paste waiting for the platform's clipboard to say what it holds.
    /// Never persisted.
    pub waiting_paste: Option<crate::workbench::app::actions::pasting::WaitingPaste>,
    /// The net each hierarchy occurrence lights under "Selected net across
    /// hierarchy", keyed by root cell view and instance path. One master
    /// placed twice has one editor session, so the session cannot hold it.
    pub occurrence_net_highlights: std::collections::BTreeMap<String, String>,
    /// Filter text in the component chooser.
    pub placement_query: String,
    /// Tabbed property dialog state (commercial-grade property editing).
    /// Boxed: the dialog's tabs carry their drafts.
    pub tabbed_property_dialog: Box<crate::properties::TabbedPropertyDialogState>,
    /// Property registry (component property schemas)
    pub property_registry: crate::properties::PropertyEditorSchema,
    /// The canvas's interaction state: its drag, hover, last click, context
    /// menu target and keyboard focus. Runtime-only.
    pub interaction: crate::workbench::app_state::interaction_state::InteractionState,
    /// Where this frame's canvas document drew, for the touch strip the
    /// shell draws over it once the document has. Each pass of the surface
    /// sets it and the shell takes it.
    pub touch_strip_canvas: Option<egui::Rect>,
    /// Whether this frame's design inspector left its place to the sheet's
    /// section: nothing it inspects is selected, or what is selected is
    /// gone. Each pass of the inspector sets it and the shell takes it.
    pub inspector_yields_to_sheet: bool,
    /// The canvas takes the keyboard on the surface's next pass: a device
    /// was armed on it from another document, whichever way the command
    /// was run, so R, M and Esc act on it at once. The surface takes it.
    pub canvas_takes_keyboard: bool,
    /// The instance whose inline edit failed to commit as the selection
    /// moved off it. It is selected again, and the inspector shows it
    /// whatever else the selection would read as, so the edit can be
    /// corrected. Each frame's inspector prepare sets it.
    pub inspector_holds_failed_edit: Option<u64>,
    /// The page Design's dock drew last. Neither page draws the other's
    /// fields, so the first pass the other page draws settles what the page
    /// left still holds.
    pub dock_page_drawn: Option<rspice_app_workbench::workbench::state::DesignDockPage>,
}

impl DesignState {
    /// Whether the Design side panel shows the component shelf rather than
    /// the Navigator.
    pub fn component_shelf_shown(&self) -> bool {
        self.design_panel == DesignPanel::ComponentShelf
    }

    /// Bring the Navigator forward in the Design side panel.
    pub(crate) fn show_navigator(&mut self) {
        self.design_panel = DesignPanel::Navigator;
    }

    /// Bring the component shelf forward in the Design side panel.
    pub fn show_component_shelf(&mut self) {
        self.design_panel = DesignPanel::ComponentShelf;
    }

    /// Whether a schematic edit is under way: an undo step still open, as
    /// while a drag is held, or a copy floating under the pointer. History
    /// waits for either to land or be cancelled.
    pub fn schematic_edit_in_progress(&self, model: &Model) -> bool {
        model.schematic.has_pending_operation() || self.floating_paste.is_some()
    }

    /// Whether a wire, a bus, a shape or a symbol's outline is part drawn,
    /// so that Backspace takes back its last point.
    pub fn outline_in_progress(&self, model: &Model) -> bool {
        let editor = &model.schematic.session.editor;
        let symbol = &self.symbol.editor;
        editor.wire_drawing.active
            || editor.bus_drawing.active
            || !editor.documentation_shape_drawing.points.is_empty()
            || (symbol.tool.draws() && symbol.has_draft())
    }

    /// What a floating Paste or Duplicate reads and writes of this state.
    pub fn floating_copy_parts(&mut self) -> FloatingCopyParts<'_> {
        FloatingCopyParts {
            floating_paste: &mut self.floating_paste,
            move_selection: &mut self.move_selection,
            stretch_selection: &mut self.stretch_selection,
            array_selection: &mut self.array_selection,
            canvas_hover: self.canvas_hover,
            canvas_view_center: self.canvas_view_center,
            clipboard: &self.schematic_clipboard,
            duplicate_external_nets: self.duplicate_external_nets,
            stimulus_exchange: &mut self.stimulus_exchange,
        }
    }

    /// What opening a properties form reads and writes of this state.
    pub fn property_form_parts(&mut self) -> PropertyFormParts<'_> {
        PropertyFormParts {
            tabbed_property_dialog: &mut self.tabbed_property_dialog,
            object_properties: &mut self.object_properties,
            rename_open: self.rename_selection.open,
            property_registry: &mut self.property_registry,
        }
    }

    /// What restoring the active schematic from the workspace reads and
    /// writes of this state.
    pub fn schematic_restore_parts(&mut self) -> SchematicRestoreParts<'_> {
        SchematicRestoreParts {
            drag: &mut self.interaction.drag,
            snap: &mut self.schematic_snap,
            routing_mode: &mut self.schematic_routing_mode,
            visibility: &mut self.schematic_visibility,
            symbol: &mut self.symbol,
        }
    }

    /// What moving the canvas to another cell view or occurrence reads and
    /// writes of this state, beside `model`, `wb` and `runs`.
    pub fn navigation_parts<'a>(
        &'a mut self,
        model: &'a mut Model,
        wb: &'a mut WorkbenchSession,
        runs: &'a RunsState,
    ) -> NavigationParts<'a> {
        NavigationParts {
            restore: SchematicRestoreParts {
                drag: &mut self.interaction.drag,
                snap: &mut self.schematic_snap,
                routing_mode: &mut self.schematic_routing_mode,
                visibility: &mut self.schematic_visibility,
                symbol: &mut self.symbol,
            },
            canvas_hover: &mut self.canvas_hover,
            canvas_view_center: &mut self.canvas_view_center,
            occurrence_net_highlights: &mut self.occurrence_net_highlights,
            model,
            wb,
            runs,
            subcircuit_source: &mut self.subcircuit_source,
        }
    }

    /// What the library's verbs move: the open stimulus, the field being
    /// typed into it, and the list's selection.
    pub(crate) fn stimulus_parts(
        &mut self,
    ) -> crate::workbench::app::actions::stimulus::LibraryParts<'_> {
        crate::workbench::app::actions::stimulus::LibraryParts {
            selection: &mut self.selected_stimulus_definition,
            editor: &mut self.stimulus_editor,
            browser: &mut self.stimulus_browser,
        }
    }

    /// What a history step reads and writes of this state.
    pub fn history_parts(&mut self, model: &Model) -> DesignHistoryParts<'_> {
        DesignHistoryParts {
            schematic_edit_in_progress: self.schematic_edit_in_progress(model),
            selected_stimulus_definition: &mut self.selected_stimulus_definition,
            stimulus_editor: &mut self.stimulus_editor,
            restore: SchematicRestoreParts {
                drag: &mut self.interaction.drag,
                snap: &mut self.schematic_snap,
                routing_mode: &mut self.schematic_routing_mode,
                visibility: &mut self.schematic_visibility,
                symbol: &mut self.symbol,
            },
        }
    }

    pub fn set_grid_style(&mut self, style: GridStyle) {
        if style.visible() {
            self.grid_restore_style = style;
        }
        self.grid = style;
    }

    /// The design frame hook. The pointer and view centre the canvas reports
    /// are the Design canvas's, so while another workspace shows there are
    /// none.
    pub fn follow_workspace(&mut self, workspace: crate::workbench::state::Workspace) {
        if workspace != crate::workbench::state::Workspace::Design {
            self.canvas_hover = None;
            self.canvas_view_center = None;
            self.canvas_size = None;
            self.canvas_hover_target = None;
        }
    }

    /// The canvas gesture in flight, set aside while the shell projects
    /// another window's document for rendering: that is not navigation, so
    /// the gesture stays owned by its own window and document, and comes
    /// back through [`Self::resume_gesture`].
    pub fn set_gesture_aside(
        &mut self,
    ) -> crate::workbench::app_state::interaction_state::DragState {
        std::mem::take(&mut self.interaction.drag)
    }

    /// Take back the gesture [`Self::set_gesture_aside`] set aside.
    pub fn resume_gesture(
        &mut self,
        drag: crate::workbench::app_state::interaction_state::DragState,
    ) {
        self.interaction.drag = drag;
    }

    /// Move the snap onto the grid the open schematic's editor snaps to, once
    /// the schematic's grid changed.
    pub fn follow_schematic_grid(&mut self, model: &crate::workbench::app_state::Model) {
        self.schematic_snap.grid_size = model.schematic.session.editor.snap_engine.grid_size;
    }

    /// The style a cycle sets next, in the upgraded toolbar's exact
    /// presentation order.
    pub fn next_grid_style(&self) -> GridStyle {
        match self.grid {
            GridStyle::Dots => GridStyle::Lines,
            GridStyle::Lines => GridStyle::Off,
            GridStyle::Off => GridStyle::Dots,
        }
    }

    /// Cycle the upgraded toolbar's exact presentation order.
    pub fn cycle_grid_style(&mut self) -> GridStyle {
        let next = self.next_grid_style();
        self.set_grid_style(next);
        next
    }

    /// The project's stimuli went away or were replaced: when a project is
    /// opened, created or closed, or its library is reverted.
    ///
    /// Everything the workspace keeps is a reading of the project before:
    /// the selection may name a stimulus the new one does not hold, the
    /// thumbnails and the preview are of its waveforms, and the scope strip
    /// sliced its library. A field being typed was committed before the
    /// project went (every route away commits it), so what is left is
    /// bookkeeping.
    pub fn on_project_changed(&mut self) {
        self.cleanup = Default::default();
        self.selected_stimulus_definition = None;
        self.stimulus_editor.clear();
        self.stimulus_browser.clear();
        self.stimulus_readings.clear();
        // A file read for a stimulus of the project that closed goes nowhere.
        self.stimulus_imports.clear();
        // What the clash question asked was about the project that closed.
        self.stimulus_exchange.close();
    }

    /// The open stimulus and the rows the list shows around it, read before
    /// the stimuli are reverted: what [`Self::on_stimuli_reverted`] keeps
    /// open.
    #[must_use]
    pub fn stimulus_place(&self, model: &Model) -> StimulusPlace {
        let library = &model.workspace.content.stimulus_library;
        let open = self
            .selected_stimulus_definition
            .as_deref()
            .and_then(|name| library.by_name(name))
            .map(|held| (held.id(), held.name().to_owned()));
        StimulusPlace {
            rows: self.stimulus_browser.listed(library),
            open,
        }
    }

    /// The stimuli were reverted to the saved ones. The stimulus that was
    /// open stays open, under its saved name, when the saved project has it;
    /// otherwise the nearest row the list showed that is still there opens,
    /// and the answer is the sentence that says so.
    pub fn on_stimuli_reverted(&mut self, place: StimulusPlace, model: &Model) -> Option<String> {
        self.on_project_changed();
        let library = &model.workspace.content.stimulus_library;
        let (open, name) = place.open?;
        let nearest = place.rows.iter().position(|row| *row == open).map_or_else(
            || library.definitions().first().map(AsRef::as_ref),
            |at| {
                place.rows[at + 1..]
                    .iter()
                    .chain(place.rows[..at].iter().rev())
                    .find_map(|row| library.get(*row))
                    .or_else(|| library.definitions().first().map(AsRef::as_ref))
            },
        );
        let reopened = library.get(open).or(nearest)?;
        self.selected_stimulus_definition = Some(reopened.name().to_owned());
        self.stimulus_browser.select(vec![reopened.id()]);
        (reopened.id() != open).then(|| {
            format!(
                "The saved project has no stimulus '{name}', so '{}' is open.",
                reopened.name()
            )
        })
    }
}

/// Where the open stimulus stood in the list before the stimuli were
/// reverted.
#[derive(Debug, Clone, Default)]
pub struct StimulusPlace {
    /// The rows in the order the list showed them.
    rows: Vec<crate::state::stimulus_library::definition::StimulusId>,
    /// The open stimulus, and its name then.
    open: Option<(
        crate::state::stimulus_library::definition::StimulusId,
        String,
    )>,
}

/// Grid, snap and wire routing: what the canvas snaps to and how wires route.
impl DesignState {
    /// Draw Grid, snap and wire routing and carry out what its reader chose.
    pub fn render_grid_snap_routing_dialog(
        &mut self,
        model: &mut Model,
        workbench: &mut WorkbenchSession,
        ctx: &egui::Context,
    ) {
        if !self.grid_snap_routing.open {
            return;
        }

        let choice =
            grid_snap_routing::show_grid_snap_routing_form(&mut self.grid_snap_routing, model, ctx);
        match choice {
            DialogChoice::Primary => {
                if let Err(error) = self.commit_grid_snap_routing(model, workbench) {
                    self.grid_snap_routing.validation_error = Some(error.message);
                    self.grid_snap_routing.focus_target = error.focus_target;
                }
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                self.grid_snap_routing.close();
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }

    /// Set the wire and bus routing everywhere it is kept: the open
    /// schematic's wire and bus drafts, the slot's routing mode, which every
    /// schematic takes back when it is activated, and the routing style the
    /// visibility policy records. A write to the open schematic alone is
    /// lost at its next activation.
    pub(crate) fn set_routing_mode(
        &mut self,
        schematic: &mut crate::state::SchematicState,
        mode: crate::state::WireRoutingMode,
    ) {
        schematic.session.editor.wire_drawing.set_routing_mode(mode);
        schematic.session.editor.bus_drawing.routing_mode = mode;
        self.schematic_routing_mode = mode;
        self.schematic_visibility.wire_routing = grid_snap_routing::routing_style(mode);
    }

    /// Apply Grid, snap and wire routing: check the whole draft, then set the
    /// grid, the snap and the routing on the slot and the open schematic
    /// together.
    pub(crate) fn commit_grid_snap_routing(
        &mut self,
        model: &mut Model,
        workbench: &mut WorkbenchSession,
    ) -> Result<(), GridSnapRoutingCommitError> {
        let transaction = self.grid_snap_routing.clone();
        if model.schematic.canvas_settings_change_blocked() {
            return Err(GridSnapRoutingCommitError::new(
                "Finish or cancel the active canvas authoring gesture before applying snap or routing settings.",
                None,
            ));
        }
        let authority = transaction.authority.as_ref().ok_or_else(|| {
            GridSnapRoutingCommitError::new("The canvas-settings authority is missing.", None)
        })?;
        authority
            .validate_presentation(&*model, grid_snap_routing::TITLE)
            .map_err(|message| GridSnapRoutingCommitError::new(message, None))?;

        let requested_pitch = transaction.draft.snap_spacing.pitch();
        let pitch_changed = requested_pitch
            .is_some_and(|pitch| pitch != model.schematic.document().document_policy.grid_pitch);
        if pitch_changed && model.schematic_edit_read_only() {
            return Err(GridSnapRoutingCommitError::new(
                "Snap spacing is project-owned and cannot be changed in this read-only view.",
                Some(grid_snap_routing::GridSnapRoutingFocusTarget::SnapSpacing),
            ));
        }

        // Finish the complete candidate before mutating any owner. A pitch
        // snaps to its grid; `Free` snaps to none, retaining the governed
        // document pitch for later reuse; the pins, junctions and wires
        // ticked as targets still catch the pointer, so a wire drawn to a pin
        // still lands on it.
        let mut snap_engine = transaction.draft.snap_engine.clone();
        snap_engine.enabled = true;
        snap_engine.snap_to_grid = requested_pitch.is_some();
        snap_engine.grid_size = requested_pitch
            .unwrap_or(model.schematic.document().document_policy.grid_pitch)
            .canvas_grid_size();
        let routing_mode = transaction.draft.wire_routing;
        if !routing_mode.is_orthogonal() && !grid_snap_routing::angled_routing_allowed(model) {
            return Err(GridSnapRoutingCommitError::new(
                grid_snap_routing::ANGLED_ROUTING_REASON,
                None,
            ));
        }

        if let Some(pitch) = requested_pitch.filter(|_| pitch_changed) {
            let changed = model.schematic.change_grid_pitch(pitch);
            if !changed {
                return Err(GridSnapRoutingCommitError::new(
                    "The schematic grid pitch could not be changed.",
                    Some(grid_snap_routing::GridSnapRoutingFocusTarget::SnapSpacing),
                ));
            }
        }

        self.set_grid_style(transaction.draft.grid_style);
        model.schematic.session.editor.snap_engine = snap_engine.clone();
        self.schematic_snap = snap_engine;
        self.set_routing_mode(&mut model.schematic, routing_mode);
        if pitch_changed {
            sync_active_schematic(model, workbench);
        }
        self.grid_snap_routing.close();
        workbench.prompt("Grid, snap and routing settings applied.");
        Ok(())
    }
}

/// Display options: the schematic visibility, the drawing-sheet layers and
/// the recovery point a change leaves.
impl DesignState {
    /// Draw Display options and carry out what its reader chose.
    pub fn render_schematic_visibility_dialog(
        &mut self,
        model: &mut Model,
        workbench: &mut WorkbenchSession,
        ctx: &egui::Context,
    ) {
        if !self.schematic_visibility_dialog.open {
            return;
        }

        let recovery_available = self.visibility_recovery_available(model);
        let choice = visibility_options::show_display_options(
            &mut self.schematic_visibility_dialog,
            recovery_available,
            ctx,
        );
        match choice {
            DialogChoice::Primary => self.apply_display_options(model, workbench),
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                self.schematic_visibility_dialog.close();
            }
            DialogChoice::Secondary => match self.restore_visibility_recovery(model) {
                Ok(()) => {
                    self.schematic_visibility_dialog.close();
                    workbench.prompt("Restored the previous schematic visibility on this device.");
                }
                Err(error) => {
                    workbench.prompt_warning(error);
                }
            },
            DialogChoice::None => {}
        }
    }

    /// Publish both drafts together and close.
    pub fn apply_display_options(&mut self, model: &mut Model, workbench: &mut WorkbenchSession) {
        let policy = self.schematic_visibility_dialog.draft;
        if policy != self.schematic_visibility {
            let recovery = self.capture_visibility_recovery(model);
            self.schematic_visibility_recovery = Some(recovery);
        }
        self.publish_visibility_policy(model, policy);
        self.drawing_sheet_layers = self.schematic_visibility_dialog.layers_draft;
        self.schematic_visibility_dialog.close();
        workbench.prompt("Display options applied on this device; the design is unchanged.");
    }

    pub(crate) fn capture_visibility_recovery(&self, model: &Model) -> SchematicVisibilityRecovery {
        SchematicVisibilityRecovery {
            view_path: model.workspace.content.active_view.display_path(),
            policy: self.schematic_visibility,
            routing_mode: self.schematic_routing_mode,
            net_highlight: model.schematic.session.editor.net_highlight.clone(),
            selection: model.schematic.session.editor.selection.clone(),
        }
    }

    fn visibility_recovery_available(&self, model: &Model) -> bool {
        self.schematic_visibility_recovery
            .as_ref()
            .is_some_and(|recovery| {
                recovery.view_path == model.workspace.content.active_view.display_path()
            })
    }

    pub(crate) fn restore_visibility_recovery(&mut self, model: &mut Model) -> Result<(), String> {
        let recovery = self
            .schematic_visibility_recovery
            .clone()
            .ok_or_else(|| "No prior schematic visibility state is available.".to_owned())?;
        if recovery.view_path != model.workspace.content.active_view.display_path() {
            return Err(
                "The active cell/view changed; its prior visibility state was not applied."
                    .to_owned(),
            );
        }
        self.schematic_visibility = recovery.policy;
        self.schematic_routing_mode = recovery.routing_mode;
        model.schematic.session.editor.wire_drawing.routing_mode = recovery.routing_mode;
        model.schematic.session.editor.bus_drawing.routing_mode = recovery.routing_mode;
        model.schematic.session.editor.net_highlight = recovery.net_highlight;
        model.schematic.session.editor.selection = recovery.selection;
        let active_key = model.workspace.content.active_schematic_reference().key();
        if let Some(mut buffer) = model.workspace.schematic_editor_mut(&active_key) {
            buffer.editor.session.editor.selection =
                model.schematic.session.editor.selection.clone();
        }
        self.schematic_visibility_recovery = None;
        Ok(())
    }

    pub(crate) fn publish_visibility_policy(
        &mut self,
        model: &mut Model,
        policy: SchematicVisibilityPolicy,
    ) {
        let current = model.schematic.session.editor.wire_drawing.routing_mode;
        let routing_mode = visibility_options::routing_mode_for(policy.wire_routing, current);
        model.schematic.session.editor.wire_drawing.routing_mode = routing_mode;
        model.schematic.session.editor.bus_drawing.routing_mode = routing_mode;
        self.schematic_routing_mode = routing_mode;
        if !policy.net_highlighting.lights_selected_net() {
            model.schematic.session.editor.net_highlight.clear();
        }
        self.schematic_visibility = policy;
    }
}

/// Design's canvas gesture is its drag.
impl CanvasGesturePort for DesignState {
    fn let_go_of_canvas_gesture(&mut self, model: &mut Model) {
        self.interaction.drag.cancel_schematic_drag(model);
    }
}

impl DesignPort for DesignState {
    fn parameter_labels(
        &self,
    ) -> rspice_schematic_editor::session::visibility::SchematicParameterLabelVisibility {
        self.schematic_visibility.parameter_labels
    }

    fn canvas_hover(&self) -> Option<(f64, f64)> {
        self.canvas_hover
    }

    fn object_being_edited(&self) -> Option<u64> {
        let part = &self.tabbed_property_dialog;
        if part.open && part.draft.has_modifications() {
            return part.component_id;
        }
        let other = &self.object_properties;
        let draft = other.draft.as_ref()?;
        (other.open && other.dirty)
            .then(|| draft.object())
            .flatten()
    }

    fn sheet_values(
        &self,
        model: &Model,
        cursor_a: Option<f64>,
        sheets: &[Option<crate::state::SheetId>],
    ) -> Vec<rspice_design::schematic::sheet_values::SheetValues> {
        crate::schematic::view::scene::sheet_values(self, model, cursor_a, sheets)
    }
}
