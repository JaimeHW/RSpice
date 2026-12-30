//! The source feature: the Netlist workspace, the Verilog-A views the Design
//! workspace opens, the landing Design shows for a project its deck owns,
//! and the source editors they share.

pub mod commands;
pub mod deck_run;
pub mod deck_setup;
mod docks;
pub mod netlist_first;
mod netlist_format;
pub mod requests;
mod source_menus;
pub mod toolbar;

use egui::Context;

use crate::state::ViewType;
use crate::state::command_catalog::CommandKey;
use crate::workbench::MessageId;
use crate::workbench::app::actions::veriloga_placement::{
    front_veriloga_device, veriloga_placement_refusal, veriloga_placement_target,
};
use crate::workbench::app::actions::veriloga_symbol::can_open_veriloga_symbol;
use crate::workbench::app::dialogs::library::new_veriloga_device::{
    self, new_veriloga_device_available_in, open_new_veriloga_device_form_in,
};
use crate::workbench::app::dialogs::library::veriloga_import;
use crate::workbench::app::dialogs::{
    source_document, source_language_tools, veriloga_build_settings,
};
use crate::workbench::app::{source_document_dialog_refusal, veriloga_build_settings_available};
use crate::workbench::chrome::title_bar::menu_entries::MenuEntry::Separator;
use crate::workbench::chrome::title_bar::menu_entries::{MenuContext, MenuEntry};
use crate::workbench::commands::code_context::{
    resolve_veriloga_compile, veriloga_compile_refusal,
};
use crate::workbench::documents::deck_files::utf8_question::AfterUtf8;
use crate::workbench::documents::netlist_document::cross_probe;
use crate::workbench::documents::source_editing::{
    ProblemStep, SourceEditingParts, cancel_veriloga_compile, consume_veriloga_compile_request,
    poll_veriloga_compile, poll_veriloga_import, refresh_symbol_standing,
    refresh_undeclared_module,
};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec, ids};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureInspector, FeatureNavigator, FeatureRegistry,
    FeatureSurface, Reads, RoutedCommand, RoutedRefusal,
};
use crate::workbench::slots::SourceState;
use crate::workbench::state::{WorkbenchSession, Workspace};
use commands::{SourceCommand, SourceRequest};
use rspice_app_services::workbench::slots::platform::foreign_import_refusal_in;
use rspice_app_state::workbench::preferences::TogglePreference;

/// The source feature.
pub struct SourceFeature;

pub use source_menus::{
    SOURCE_EDIT_MENU, SOURCE_EDITOR_MENU, SOURCE_FOLDING_MENU, SOURCE_VIEW_ROWS,
};

impl Feature for SourceFeature {
    type State = SourceState;
    type Session = WorkbenchSession;
    type Handles = crate::workbench::documents::source_editing::SourceHandles;
    /// The source editor's right-click menu offers these, each greyed while
    /// the dispatcher would not run it.
    const MENU_AVAILABILITY: &'static [CommandKey] = &[
        SourceCommand::ShowValueAtCaret.key(),
        SourceCommand::GoToDefinition.key(),
        SourceCommand::FindReferences.key(),
        SourceCommand::RenameSymbol.key(),
        SourceCommand::FormatDocument.key(),
        SourceCommand::SignatureHelp.key(),
        SourceCommand::WorkspaceSymbols.key(),
        SourceCommand::ApplyQuickFix.key(),
        SourceCommand::ShowInSchematic.key(),
        SourceCommand::PlotNodeVoltage.key(),
        SourceCommand::PlotDeviceCurrent.key(),
        ids::UNDO,
        ids::REDO,
        ids::CUT,
        ids::COPY,
        ids::PASTE,
        ids::SELECT_ALL,
        SourceCommand::ToggleLineComment.key(),
    ];

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<SourceCommand>();
        registry.toolbars(toolbar::TOOLBARS);
        registry.dialogs(DIALOGS);
        registry.navigator(FeatureNavigator {
            show: docks::show_navigator,
        });
        registry.inspector(FeatureInspector {
            show: docks::show_inspector,
            // Nothing the section draws holds an edit for the shell to commit.
            commit_pending_edit: |_, _| {},
        });
        // The landing a deck-owned project shows in Design while it has no
        // schematic: the shell draws it in the document's place.
        registry.surface(FeatureSurface {
            show: netlist_first::show,
        });
        registry.routed(ROUTED);
        registry.routed_refusals(ROUTED_REFUSALS);
    }
}

/// The workbench commands the source feature takes a part in: Find on the
/// Netlist workspace opens the deck's own find bar, and View > Zoom over a
/// source editor sizes the editors' text, as the editor's own Ctrl+= and
/// Ctrl+- do. The shell asks it before the design feature, which would take
/// both there too. Run runs the project's simulation whatever is in front:
/// on the Netlist workspace, while a deck is what Run runs, it checks that
/// deck and runs it as written; on every other workspace it runs the
/// project's deck while the deck is the project's simulation, a project
/// opened from a deck with no design. Check and netlist checks the same deck
/// as Run would. With the plan as the target, Simulate's Run and check take
/// them.
const ROUTED: &[RoutedCommand<SourceFeature>] = &[
    RoutedCommand {
        key: ids::FIND_IN_DESIGN,
        takes: |reads| reads.wb.workspace == Workspace::Netlist,
        enabled: |_| true,
        execute: |cx| cx.state.netlist.find.open = true,
    },
    RoutedCommand {
        key: ids::ZOOM_IN,
        takes: source_editor_in_front,
        enabled: |reads| reads.model.preferences.editor_font_size_can_step(1),
        execute: |cx| cx.model.preferences.step_editor_font_size(1),
    },
    RoutedCommand {
        key: ids::ZOOM_OUT,
        takes: source_editor_in_front,
        enabled: |reads| reads.model.preferences.editor_font_size_can_step(-1),
        execute: |cx| cx.model.preferences.step_editor_font_size(-1),
    },
    RoutedCommand {
        key: ids::ZOOM_ONE_TO_ONE,
        takes: source_editor_in_front,
        enabled: |reads| !reads.model.preferences.editor_font_size_is_actual(),
        execute: |cx| cx.model.preferences.reset_editor_font_size(),
    },
    RoutedCommand {
        key: ids::RUN_SIMULATION,
        takes: runs_a_deck,
        // The deck Run names runs once it can be read: a deck whose file is
        // missing waits until it is found. A run being prepared is Stop's.
        enabled: |reads| {
            let execution = &reads.model.simulation.execution;
            !execution.has_active_execution()
                && !execution.trigger_simulation
                && reads.runs.preparing_deck.is_none()
                && run_deck_readable(reads)
                && empty_run_deck(reads).is_none()
        },
        execute: deck_run::request_deck_run,
    },
    RoutedCommand {
        key: ids::CHECK_AND_NETLIST,
        takes: runs_a_deck,
        // A deck whose file is missing has nothing to check until it is
        // found, nor an empty one. A deck being prepared is Stop's.
        enabled: |reads| {
            reads.runs.preparing_deck.is_none()
                && run_deck_readable(reads)
                && empty_run_deck(reads).is_none()
        },
        execute: deck_run::check_deck,
    },
];

/// Why Run and Check and netlist are greyed on the deck Run runs, where
/// that deck gives the reason: it is empty, which the press says too.
const ROUTED_REFUSALS: &[RoutedRefusal<SourceFeature>] = &[
    RoutedRefusal {
        key: ids::RUN_SIMULATION,
        refusal: empty_run_deck,
    },
    RoutedRefusal {
        key: ids::CHECK_AND_NETLIST,
        refusal: empty_run_deck,
    },
];

/// What a press of Run or Check and netlist says of the deck Run runs on
/// the Netlist workspace while it holds nothing but blanks: "The deck
/// rc.cir is empty." `None` while it holds a word, while a deck is being
/// prepared, and on every other workspace, where the press opens the
/// project's deck first. Whether the text is blank is read once for each
/// revision of it, not on every frame.
fn empty_run_deck(reads: &Reads<'_, SourceFeature>) -> Option<String> {
    if reads.wb.workspace != Workspace::Netlist || reads.runs.preparing_deck.is_some() {
        return None;
    }
    let deck = crate::workbench::slots::manual_deck_in(&reads.state.netlist)?;
    deck_run::is_blank_at_revision(deck.text).then(|| {
        reads
            .wb
            .messages()
            .format(MessageId::NetlistDeckEmpty, &[("name", deck.name)])
    })
}

/// Whether a source editor is in front, so a view command is its text's.
fn source_editor_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    reads.wb.active_source_editor.is_some()
}

/// Whether Run runs a deck rather than the plan: on the Netlist workspace,
/// while a deck is the tab Run runs; on every other, while the project's
/// simulation is its deck.
fn runs_a_deck(reads: &Reads<'_, SourceFeature>) -> bool {
    if reads.wb.workspace == Workspace::Netlist {
        matches!(
            reads.state.netlist.run_target(),
            crate::workbench::documents::netlist_tabs::RunTarget::Deck(_)
        )
    } else {
        crate::workbench::documents::deck_files::project_run_deck(reads.model, &reads.state.netlist)
            .is_some()
    }
}

/// Whether the deck Run runs can be read: on the Netlist workspace, while
/// it is open; on every other, until its file is found missing, as Run
/// opens a deck that is not open yet.
fn run_deck_readable(reads: &Reads<'_, SourceFeature>) -> bool {
    if reads.wb.workspace == Workspace::Netlist {
        reads.state.netlist.run_deck().is_some()
    } else {
        crate::workbench::documents::deck_files::project_run_deck(reads.model, &reads.state.netlist)
            .is_some_and(|deck| !deck.missing)
    }
}

/// Why no deck can be opened or added now, as the shell's deck transactions
/// refuse one. A deck a project is made for (`new_project`) replaces what is
/// open, which waits for a run in progress to end. One the open project takes
/// goes in beside a run, which has its own copy of what it runs, unless the
/// project is open read-only, naming the folder or the window that keeps it
/// so.
pub(crate) fn deck_open_refusal(
    model: &crate::workbench::app_state::Model,
    new_project: bool,
) -> Option<std::borrow::Cow<'static, str>> {
    use std::borrow::Cow;
    if new_project {
        return model
            .simulation
            .execution
            .has_active_execution()
            .then_some(Cow::Borrowed("a run is in progress"));
    }
    model.safe_mode.read_only_summary().map(Cow::Owned)
}

/// A command greyed for `reason`: a fixed clause as it is, and one that names
/// a file, a folder or a window as a sentence built at run time.
fn refused(reason: std::borrow::Cow<'static, str>) -> CommandAvailability {
    match reason {
        std::borrow::Cow::Borrowed(reason) => CommandAvailability::Disabled(reason),
        std::borrow::Cow::Owned(reason) => CommandAvailability::refused(reason),
    }
}

/// The dialog steps the feature draws, under the keys the shell's dialog
/// order lists them by: the source document dialogs, Rename symbol, New Verilog-A device, Import Verilog/Verilog-A/AMS, Replace
/// source from file and Build settings. Each is open while its form is.
const DIALOGS: &[FeatureDialog<SourceFeature>] = &[
    FeatureDialog {
        key: DialogKey("code.source_document"),
        is_open: |code| {
            code.source_editing.source_document_dialog
                || code.source_editing.source_file_dialog.is_some()
        },
        render: SourceFeature::render_source_document_dialog,
    },
    FeatureDialog {
        key: DialogKey("code.rename_symbol"),
        is_open: |code| code.source_editing.language_tools.is_some() || code.deck_rename.is_some(),
        render: SourceFeature::render_rename_symbol_form,
    },
    FeatureDialog {
        key: DialogKey("code.new_veriloga_device"),
        is_open: |code| code.new_veriloga_device.open,
        render: SourceFeature::render_new_veriloga_device_form,
    },
    FeatureDialog {
        key: DialogKey("code.veriloga_import"),
        is_open: |code| code.source_editing.veriloga.import_form.is_some(),
        render: SourceFeature::render_veriloga_import_dialog,
    },
    FeatureDialog {
        key: DialogKey("code.veriloga_build_settings"),
        is_open: |code| code.veriloga_build_settings.is_some(),
        render: SourceFeature::render_veriloga_build_settings,
    },
];

/// Why a command the feature cannot run here says no more than that.
const UNAVAILABLE: &str = "command is unavailable in this context";

/// Why a command of the Verilog-A view in front is off: there is none, or
/// its source is not the project's.
fn veriloga_view_refusal(model: &crate::workbench::app_state::Model) -> &'static str {
    if model.workspace.content.active_view_is_hdl_source() {
        "the module's source is not in an open project"
    } else {
        "no Verilog-A view is open in Design"
    }
}

impl CommandSet for SourceCommand {
    type Feature = SourceFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// The source editor's own commands are offered only while a source
    /// editor is the document on screen, and language navigation only where
    /// the document's language service answers it. Elsewhere they are hidden
    /// rather than offered disabled. A deck answers all three through the
    /// engine's index of it and its includes.
    fn offered(self, reads: &Reads<'_, SourceFeature>) -> bool {
        if !self.source_editor_only() {
            return true;
        }
        // Only a line of the generated netlist was written from a schematic.
        if self == Self::ShowInSchematic {
            return reads.wb.active_source_editor.is_some()
                && netlist_page_on_screen(reads)
                && cross_probe::generated_netlist_in_front(&reads.state.netlist);
        }
        // A value is read from a deck's text: a comparison lists two texts'
        // lines, and a Verilog-A view's hovers are its own.
        if self == Self::ShowValueAtCaret {
            return reads.wb.active_source_editor.is_some()
                && netlist_page_on_screen(reads)
                && !reads.state.netlist.front.is_comparison();
        }
        // A plot is of the name under the caret, so each is offered only on
        // a name of its kind, in a document a run can be of.
        if let Some(quantity) = plot_quantity(self) {
            let netlist = &reads.state.netlist;
            return reads.wb.active_source_editor.is_some()
                && netlist_page_on_screen(reads)
                && cross_probe::plottable_document_in_front(netlist)
                && cross_probe::caret_name(reads.model, netlist)
                    .and_then(|name| quantity.of(name))
                    .is_some();
        }
        reads
            .wb
            .active_source_editor
            .is_some_and(|editor| !self.navigates_source_language() || editor.navigable)
    }

    fn checked(self, reads: &Reads<'_, SourceFeature>) -> Option<bool> {
        (self == Self::ToggleWordWrap).then(|| {
            reads
                .model
                .preferences
                .toggle(TogglePreference::EditorWordWrap)
        })
    }

    /// A source editor takes its own commands, and refuses the ones that
    /// would change a read-only document's text. Each window the deck draws
    /// is offered only on the Netlist workspace. Find and Manage act on every
    /// code document: the deck and a Verilog-A cell view in Design.
    fn availability(self, reads: &Reads<'_, SourceFeature>) -> CommandAvailability {
        let model = reads.model;
        let code = &reads.state.source_editing;
        let messages = reads.wb.messages();
        let (enabled, reason) = match self {
            Self::NewVerilogADevice => (
                new_veriloga_device_available_in(model),
                "no library can be written",
            ),
            // Refused before the picker opens, so no file is asked for that
            // could not be opened.
            Self::OpenNetlist | Self::NewDeck => {
                let new_project = !reads.platform.project_lifecycle.is_open();
                match deck_open_refusal(model, new_project) {
                    Some(reason) => return refused(reason),
                    None => (true, UNAVAILABLE),
                }
            }
            Self::SaveDeckAs => (
                cfg!(not(target_arch = "wasm32")) && reads.state.netlist.front_deck().is_some(),
                if cfg!(target_arch = "wasm32") {
                    "decks are saved as files on the desktop"
                } else {
                    "no deck is open"
                },
            ),
            Self::SaveNetlistAsDeck => match deck_open_refusal(model, false).or_else(|| {
                crate::workbench::surfaces::netlist::transfer::unbuilt_refusal(model, messages)
                    .map(std::borrow::Cow::Owned)
            }) {
                Some(reason) => return refused(reason),
                None => (
                    !model.netlist_artifacts.generated_source.trim().is_empty(),
                    "the netlist has not been generated",
                ),
            },
            Self::ExportDeck | Self::ExportDeckFiles => (
                reads.state.netlist.front_deck().is_some(),
                "no deck is open",
            ),
            Self::ImportLtspiceSchematic
            | Self::ImportQspiceSchematic
            | Self::ImportKicadSchematic => {
                match foreign_import_refusal_in(model, reads.platform) {
                    Some(refusal) => (false, refusal),
                    None => (true, UNAVAILABLE),
                }
            }
            // The deck in front exports, and a deck whose file is missing
            // has nothing to export until it is found. Away from the deck,
            // the design exports, and a schematic with no part has nothing
            // to export.
            Self::ExportNetlist if reads.wb.workspace != Workspace::Netlist => {
                if model.plan_root_refusal().is_some() {
                    return CommandAvailability::refused(
                        messages.text(MessageId::NetlistExportNoCircuit),
                    );
                }
                (true, UNAVAILABLE)
            }
            Self::ExportNetlist => (
                !toolbar::missing_deck_in_front(reads),
                "the deck's file is missing",
            ),
            Self::ImportVerilogA | Self::GenerateNetlist => (true, UNAVAILABLE),
            // The locator owns every reason the jump cannot be made, so the
            // disabled explanation is the one the execution would have hit.
            Self::ShowInNetlist if !schematic_in_front(reads) => {
                (false, "open a schematic or testbench")
            }
            Self::ShowInNetlist => match model.show_in_netlist_block() {
                None => (true, UNAVAILABLE),
                Some(block) => (false, block),
            },
            Self::ShowInSchematic => {
                let netlist = &reads.state.netlist;
                let name = cross_probe::caret_name(model, netlist);
                match cross_probe::schematic_target(model, netlist, name) {
                    Ok(_) => (true, UNAVAILABLE),
                    Err(reason) => (false, reason),
                }
            }
            Self::PlotNodeVoltage | Self::PlotDeviceCurrent => {
                let netlist = &reads.state.netlist;
                let target = plot_quantity(self)
                    .zip(cross_probe::caret_name(model, netlist))
                    .ok_or(cross_probe::NOT_A_NAME)
                    .and_then(|(quantity, name)| {
                        cross_probe::plot_target(model, netlist, reads.runs, quantity, name)
                    });
                match target {
                    Ok(_) => (true, UNAVAILABLE),
                    Err(reason) => (false, reason),
                }
            }
            Self::ShowRunDeck => (runs_a_deck(reads), "Run runs the test, not a deck"),
            // A Verilog-A file's operations are its row's on the Files rail;
            // only a deck has this dialog.
            Self::ManageSourceDocument => match source_document_dialog_refusal(
                reads.wb.workspace,
                model,
                &reads.state.netlist,
                reads.platform,
                messages,
            ) {
                Some(refusal) => return CommandAvailability::refused(refusal),
                None => (true, UNAVAILABLE),
            },
            // A deck answers through its index: greyed, saying why, while
            // the deck has none, as the press says.
            Self::GoToDefinition | Self::FindReferences | Self::RenameSymbol => {
                let editor = reads.wb.active_source_editor;
                let navigable = editor.is_some_and(|editor| {
                    editor.navigable && (self != Self::RenameSymbol || editor.editable)
                });
                if navigable && let Some(reason) = deck_index_refusal(reads, self) {
                    return CommandAvailability::refused(reason);
                }
                (navigable, "the document is read-only")
            }
            // A directive's signature needs no index: a press says why there
            // is none at the caret.
            Self::SignatureHelp => (netlist_page_on_screen(reads), UNAVAILABLE),
            Self::WorkspaceSymbols => {
                if let Some(reason) = deck_index_refusal(reads, self) {
                    return CommandAvailability::refused(reason);
                }
                (netlist_page_on_screen(reads), UNAVAILABLE)
            }
            Self::ApplyQuickFix => {
                let netlist = &reads.state.netlist;
                if !netlist_page_on_screen(reads)
                    || !crate::workbench::documents::netlist_document::active_netlist_source_is_editable_in(
                        model, netlist,
                    )
                {
                    (false, "the document is read-only")
                } else {
                    (
                        crate::workbench::documents::netlist_document::language::preferred_quick_fix_available(
                            netlist,
                        ),
                        "there is no fix at the caret",
                    )
                }
            }
            Self::RebuildNetlist if !netlist_page_on_screen(reads) => {
                (false, "open the Netlist workspace")
            }
            Self::RebuildNetlist => (
                reads.state.netlist.front.shows_generated(),
                "bring the generated netlist to the front",
            ),
            Self::CompareGeneratedRevisions => (
                netlist_page_on_screen(reads)
                    && !reads.state.netlist.generated_history.is_empty()
                    && model.netlist_artifacts.generated_document.is_some(),
                UNAVAILABLE,
            ),
            // This gate was written for the compile command and never
            // attached, so the button stayed enabled with no bundle, no
            // selected source, an empty root, a compile already running, or a
            // read-only project -- and then the surface refused the request it
            // had just been handed.
            Self::CompileVerilogA => (
                resolve_veriloga_compile(model, code, reads.platform),
                veriloga_compile_refusal(model, code, reads.platform),
            ),
            Self::CancelVerilogACompile => (
                code.veriloga.compiles.busy(),
                "no Verilog-A compile is running",
            ),
            // Build settings opens on a read-only project too, to be read;
            // its Save is what that refuses.
            Self::VerilogABuildSettings => (
                veriloga_build_settings_available(model, reads.platform),
                veriloga_view_refusal(model),
            ),
            Self::VerilogAOpenSymbol => (
                can_open_veriloga_symbol(model),
                if model.workspace.content.active_view_is_hdl_source() {
                    "the cell has no symbol until its module compiles"
                } else {
                    veriloga_view_refusal(model)
                },
            ),
            // Greyed, saying why, while there is nothing to place or nowhere
            // to place it.
            Self::VerilogAPlace => match front_veriloga_device(model, &code.veriloga) {
                None => (false, veriloga_view_refusal(model)),
                Some(device) => match veriloga_placement_refusal(model, &code.veriloga, &device) {
                    Some(refusal) => {
                        return CommandAvailability::refused(refusal.sentence(&device.view));
                    }
                    None => (true, UNAVAILABLE),
                },
            },
            // Wrap is every source editor's, read-only or not.
            Self::ToggleWordWrap => (true, UNAVAILABLE),
            // Every source editor can be stepped through, read-only or not; a
            // deck with no problem has none to step to, which the press says.
            Self::NextProblem | Self::PreviousProblem
                if reads.wb.active_source_editor.is_some()
                    && netlist_page_on_screen(reads)
                    && !deck_has_problems(reads) =>
            {
                return CommandAvailability::refused(
                    messages.text(MessageId::SourceDiagnosticNone),
                );
            }
            Self::NextProblem
            | Self::PreviousProblem
            | Self::ShowProblemAtCaret
            | Self::ShowValueAtCaret => (
                reads.wb.active_source_editor.is_some(),
                "no document is open",
            ),
            // A deck its check found errors in is not formatted, which the
            // press says.
            Self::FormatDocument
                if editor_takes(reads.wb, self)
                    && netlist_page_on_screen(reads)
                    && reads.state.netlist.diagnostics.summary().current_errors > 0 =>
            {
                return CommandAvailability::refused(
                    messages.text(MessageId::NetlistFormatHasErrors),
                );
            }
            // A SPICE deck and a build profile write no block comment.
            Self::ToggleBlockComment
                if !reads
                    .wb
                    .active_source_editor
                    .is_some_and(|editor| editor.block_comments) =>
            {
                (false, "the document's language has no block comments")
            }
            Self::ToggleLineComment
            | Self::ToggleBlockComment
            | Self::IndentLines
            | Self::OutdentLines
            | Self::DuplicateLine
            | Self::DeleteLine
            | Self::MoveLineUp
            | Self::MoveLineDown
            | Self::GoToMatchingBracket
            | Self::GoToLine
            | Self::FindCodeDocument
            | Self::ReplaceInCodeDocument
            | Self::FindNextInCode
            | Self::FindPreviousInCode
            | Self::FormatDocument
            | Self::FoldSelection
            | Self::UnfoldAtCaret
            | Self::FoldAll
            | Self::UnfoldAll => (editor_takes(reads.wb, self), "the document is read-only"),
        };
        if enabled {
            CommandAvailability::Available
        } else {
            CommandAvailability::Disabled(reason)
        }
    }

    fn execute(self, cx: &mut Cx<'_, SourceFeature>) {
        match self {
            Self::NewVerilogADevice => {
                open_new_veriloga_device_form_in(cx.model, &mut cx.state.new_veriloga_device);
            }
            Self::ExportNetlist => open_export_dialog(cx),
            Self::RebuildNetlist => cx.state.generated.rebuild(),
            Self::CompareGeneratedRevisions => {
                let netlist = &mut cx.state.netlist;
                netlist.comparison_dialog.open = true;
                netlist.comparison_dialog.error = None;
                netlist.comparison_dialog.selected_history_index =
                    netlist.generated_history.len().saturating_sub(1);
            }
            Self::CancelVerilogACompile => {
                cancel_veriloga_compile(cx.model, &mut cx.state.source_editing, cx.wb);
            }
            // The focused editor's page takes the step as it draws.
            Self::NextProblem => cx.wb.outbox.push(ProblemStep::Next),
            Self::ToggleWordWrap => {
                let wraps = cx
                    .model
                    .preferences
                    .toggle(TogglePreference::EditorWordWrap);
                cx.model
                    .preferences
                    .set_toggle(TogglePreference::EditorWordWrap, !wraps);
            }
            Self::PreviousProblem => cx.wb.outbox.push(ProblemStep::Previous),
            Self::ShowProblemAtCaret => cx.wb.outbox.push(ProblemStep::AtCaret),
            Self::ShowValueAtCaret => cx
                .wb
                .outbox
                .push(crate::workbench::documents::netlist_document::ShowValueAtCaret),
            // Asked of the source editor on screen, which refuses an edit of
            // a read-only document; with none on screen there is nothing for
            // them to act on.
            Self::ToggleLineComment
            | Self::ToggleBlockComment
            | Self::IndentLines
            | Self::OutdentLines
            | Self::DuplicateLine
            | Self::DeleteLine
            | Self::MoveLineUp
            | Self::MoveLineDown
            | Self::GoToMatchingBracket
            | Self::GoToLine
            | Self::FindCodeDocument
            | Self::ReplaceInCodeDocument
            | Self::FindNextInCode
            | Self::FindPreviousInCode
            | Self::FormatDocument
            | Self::FoldSelection
            | Self::UnfoldAtCaret
            | Self::FoldAll
            | Self::UnfoldAll => {
                if editor_takes(cx.wb, self)
                    && let Some(request) = self.source_editor_request()
                {
                    cx.wb.outbox.push(request);
                }
            }
            // Each of these still reaches past the feature's own parts, so
            // the shell carries it out over the whole application as its
            // table did, straight after this call returns.
            Self::OpenNetlist => cx.wb.outbox.push(SourceRequest::OpenNetlist),
            Self::NewDeck => cx.wb.outbox.push(SourceRequest::NewDeck),
            Self::SaveDeckAs => cx.wb.outbox.push(SourceRequest::SaveDeckAs),
            Self::SaveNetlistAsDeck => cx.wb.outbox.push(SourceRequest::SaveNetlistAsDeck),
            Self::ExportDeck => export_deck(cx, false),
            Self::ExportDeckFiles => export_deck(cx, true),
            Self::ImportVerilogA => cx.wb.outbox.push(SourceRequest::ImportVerilogA),
            Self::ImportLtspiceSchematic => {
                cx.wb.outbox.push(SourceRequest::ImportLtspiceSchematic);
            }
            Self::ImportQspiceSchematic => {
                cx.wb.outbox.push(SourceRequest::ImportQspiceSchematic);
            }
            Self::ImportKicadSchematic => {
                cx.wb.outbox.push(SourceRequest::ImportKicadSchematic);
            }
            Self::GenerateNetlist => cx.wb.outbox.push(SourceRequest::GenerateNetlist),
            Self::ShowInNetlist => cx.wb.outbox.push(SourceRequest::ShowInNetlist),
            Self::ShowInSchematic => show_in_schematic(cx),
            Self::PlotNodeVoltage | Self::PlotDeviceCurrent => {
                if let Some(quantity) = plot_quantity(self) {
                    plot_from_source(cx, quantity);
                }
            }
            // Away from the Netlist workspace the deck Run names is the
            // project's, shown in front of the Netlist workspace as Open
            // SPICE deck shows it.
            Self::ShowRunDeck if cx.wb.workspace != Workspace::Netlist => {
                cx.wb
                    .outbox
                    .push(crate::workbench::framework::requests::ShowProjectDeck);
            }
            Self::ShowRunDeck => {
                use crate::workbench::documents::deck_files;
                // The deck Run names is the open one, or the one whose file
                // is missing, which stands in its missing state.
                if let crate::workbench::documents::netlist_tabs::RunTarget::Deck(id) =
                    cx.state.netlist.run_target()
                    && !deck_files::show_deck(cx.model, &mut cx.state.netlist, id)
                {
                    deck_files::show_missing_deck(cx.model, &mut cx.state.netlist, id);
                }
            }
            Self::ManageSourceDocument => cx.wb.outbox.push(SourceRequest::ManageSourceDocument),
            Self::GoToDefinition => cx.wb.outbox.push(SourceRequest::GoToDefinition),
            Self::FindReferences => cx.wb.outbox.push(SourceRequest::FindReferences),
            Self::RenameSymbol => cx.wb.outbox.push(SourceRequest::RenameSymbol),
            // The deck editor on screen opens the hint at its caret as it
            // draws, once the menu that asked has closed.
            Self::SignatureHelp => cx
                .wb
                .outbox
                .push(crate::workbench::documents::netlist_document::language::ShowSignatureAtCaret),
            Self::WorkspaceSymbols => {
                match crate::workbench::documents::netlist_document::language::open_workspace_symbols(
                    cx.model,
                    &mut cx.state.netlist,
                    cx.wb,
                ) {
                    Ok(said) => cx.wb.prompt(said),
                    Err(refusal) => cx.wb.prompt_warning(refusal),
                }
            }
            Self::ApplyQuickFix => cx.wb.outbox.push(SourceRequest::ApplyNetlistQuickFix),
            Self::CompileVerilogA => cx.wb.outbox.push(SourceRequest::CompileVerilogA),
            Self::VerilogABuildSettings => {
                cx.wb.outbox.push(SourceRequest::VerilogABuildSettings);
            }
            Self::VerilogAOpenSymbol => cx.wb.outbox.push(SourceRequest::VerilogAOpenSymbol),
            Self::VerilogAPlace => {
                if let Err(refusal) =
                    crate::workbench::surfaces::veriloga::place_veriloga_device(cx, None)
                    && let Some(device) =
                        front_veriloga_device(cx.model, &cx.state.source_editing.veriloga)
                {
                    cx.wb.prompt_warning(refusal.sentence(&device.view));
                }
            }
        }
    }
}

/// Whether the source editor on screen takes `command`: one is there, and it
/// accepts the request, which a read-only editor refuses when the request
/// would change its text.
fn editor_takes(wb: &WorkbenchSession, command: SourceCommand) -> bool {
    match (wb.active_source_editor, command.source_editor_request()) {
        (Some(editor), Some(request)) => editor.editable || !request.mutates_source(),
        _ => false,
    }
}

/// Open the schematic the generated line under the caret was written from,
/// at the SPICE directive note that wrote the line, at the net under the
/// caret when the line connects it, else at the instance the line is the
/// card of. The name is read from the text as it stands, not from the frame
/// before.
pub(crate) fn show_in_schematic(cx: &mut Cx<'_, SourceFeature>) {
    if !cross_probe::generated_netlist_in_front(&cx.state.netlist) {
        return;
    }
    let name = cross_probe::caret_name_now(cx.model, &mut cx.state.netlist);
    show_line_in_schematic(cx, name.as_ref());
}

/// Open the schematic at what wrote the generated line under the caret: at
/// the net `name` names when the line connects it, else at the SPICE
/// directive note or the part that wrote the line, as Netlist details'
/// Show in schematic asks with no name.
pub(crate) fn show_line_in_schematic(
    cx: &mut Cx<'_, SourceFeature>,
    name: Option<&cross_probe::CaretName>,
) {
    match cross_probe::schematic_target(cx.model, &cx.state.netlist, name) {
        Ok(cross_probe::SchematicTarget::Instance(usage)) => {
            cx.wb.outbox.push(SourceRequest::OpenCellInstance(usage));
        }
        Ok(cross_probe::SchematicTarget::Net { schematic, net }) => {
            cx.wb
                .outbox
                .push(SourceRequest::ShowNetInSchematic { schematic, net });
        }
        Ok(cross_probe::SchematicTarget::DirectiveNote {
            schematic,
            note,
            line,
        }) => {
            cx.wb.outbox.push(SourceRequest::ShowDirectiveNote {
                schematic,
                note,
                line,
            });
        }
        Err(reason) => {
            let text = cx.wb.messages().format(
                MessageId::NetlistCannotShowInSchematic,
                &[("reason", reason)],
            );
            cx.wb.prompt_warning(text);
        }
    }
}

/// The quantity a plot command asks the run for.
const fn plot_quantity(command: SourceCommand) -> Option<cross_probe::PlotQuantity> {
    match command {
        SourceCommand::PlotNodeVoltage => Some(cross_probe::PlotQuantity::Voltage),
        SourceCommand::PlotDeviceCurrent => Some(cross_probe::PlotQuantity::Current),
        _ => None,
    }
}

/// What Place in <schematic> is called where it is shown: by the schematic
/// it places the device in front in, or by its own label while there is
/// none.
pub fn veriloga_place_label(
    model: &crate::workbench::app_state::Model,
    veriloga: &crate::workbench::documents::source_editing::VerilogAWorkbenchState,
    messages: crate::workbench::MessageCatalog,
) -> &'static str {
    front_veriloga_device(model, veriloga)
        .and_then(|device| veriloga_placement_target(model, &device))
        .map_or(
            SourceCommand::VerilogAPlace.declared_spec().label,
            |target| {
                crate::workbench::framework::command_registry::kept_sentence(
                    &messages.format(MessageId::VerilogAPlaceIn, &[("schematic", &target.cell)]),
                )
            },
        )
}

/// What the source editor menu's row of `key` reads where it names what the
/// caret is on: `Plot V(out)` for the node `out`, `Plot I(R1)` for `R1`.
/// The page's menu and the host's read it alike.
pub fn source_menu_label(
    key: CommandKey,
    model: &crate::workbench::app_state::Model,
    netlist: &crate::workbench::documents::netlist_document::NetlistDocumentState,
    messages: crate::workbench::MessageCatalog,
) -> Option<String> {
    let quantity = plot_quantity(SourceCommand::from_key(key)?)?;
    let (name, _) = quantity.of(cross_probe::caret_name(model, netlist)?)?;
    Some(messages.format(
        MessageId::NetlistPlotVector,
        &[("vector", &quantity.vector(name))],
    ))
}

/// Put the quantity of the name under the caret on the waveform viewer's
/// plot, from the run of the document in front. The name is read from the
/// text as it stands.
fn plot_from_source(cx: &mut Cx<'_, SourceFeature>, quantity: cross_probe::PlotQuantity) {
    use crate::workbench::framework::requests::ShowWaveforms;
    use rspice_results::result_presentation::{
        AnalysisPresentationKey, SourceWaveformPresentationKey,
    };
    let target = cross_probe::caret_name_now(cx.model, &mut cx.state.netlist)
        .ok_or(cross_probe::NOT_A_NAME)
        .and_then(|name| {
            cross_probe::plot_target(cx.model, &cx.state.netlist, cx.runs, quantity, &name)
        });
    let target = match target {
        Ok(target) => target,
        Err(reason) => {
            let text = cx
                .wb
                .messages()
                .format(MessageId::NetlistCannotPlot, &[("reason", reason)]);
            cx.wb.prompt_warning(text);
            return;
        }
    };
    if !cx.model.simulation.select_run_by_sequence(target.run)
        || !cx.model.simulation.select_analysis(target.analysis)
    {
        return;
    }
    let Some(run) = cx.model.simulation.active_run() else {
        return;
    };
    let Some((analysis, waveform)) = run.analyses.get(target.analysis).and_then(|analysis| {
        analysis
            .waveforms
            .get(target.waveform)
            .map(|waveform| (analysis, waveform))
    }) else {
        return;
    };
    let key = SourceWaveformPresentationKey::new(
        AnalysisPresentationKey::new(run.dataset_id, analysis),
        waveform.name.clone(),
    );
    let shown = waveform.visible;
    // Raised before the viewer's command and taken after it, as every
    // hand-off into the waveform viewer is.
    cx.wb.outbox.push(ShowWaveforms {
        visibility: vec![(key, shown)],
        selected: None,
    });
    cx.execute(ids::RESULT_WAVEFORMS);
}

/// Export what the Netlist workspace has in front: a deck, or one of its
/// includes, exports the deck as it is in the editor; otherwise the export
/// dialog opens over the page, and anywhere else the design's netlist is
/// exported straight away.
fn open_export_dialog(cx: &mut Cx<'_, SourceFeature>) {
    let shows_deck = cx.wb.workspace == Workspace::Netlist && cx.state.netlist.front.shows_deck();
    if shows_deck {
        let unfit = cx.state.unfit_in_front(false);
        let again = AfterUtf8::Command(SourceCommand::ExportNetlist.key());
        if cx.state.ask_for_utf8(unfit, again) {
            return;
        }
    }
    if shows_deck && let Some(deck) = cx.state.netlist.front_deck() {
        crate::workbench::menu_bar::netlist_actions::action_export_deck_with_io(
            cx.model,
            deck,
            cx.handles.export_io,
            cx.wb.messages(),
        );
    } else if cx.wb.workspace == Workspace::Netlist {
        cx.state
            .generated
            .look_again(cx.model.netlist_artifacts.generation_refusal.as_ref());
        let dialog = &mut cx.state.netlist.export_dialog;
        dialog.open = true;
        dialog.error = None;
    } else {
        cx.wb.outbox.push(SourceRequest::ExportNetlist);
    }
}

/// Export deck… or, `with_files`, Export deck and files (ZIP)…. A deck file
/// is written here, alone as it is or as one .zip with every file it reads;
/// a deck the project keeps as text is the shell's to export, which in the
/// browser downloads it.
fn export_deck(cx: &mut Cx<'_, SourceFeature>, with_files: bool) {
    use crate::workbench::menu_bar::netlist_actions::{
        action_export_deck_files_with_io, action_export_deck_with_io,
    };
    let kept = cx
        .state
        .netlist
        .front_deck()
        .is_some_and(|deck| deck.is_stored());
    // The files of a deck on disk go into the .zip as UTF-8 as they are.
    if kept || !with_files {
        let unfit = cx.state.unfit_in_front(with_files);
        let again = AfterUtf8::Command(if with_files {
            SourceCommand::ExportDeckFiles.key()
        } else {
            SourceCommand::ExportDeck.key()
        });
        if cx.state.ask_for_utf8(unfit, again) {
            return;
        }
    }
    match cx.state.netlist.front_deck() {
        Some(deck) if !deck.is_stored() => {
            let messages = cx.wb.messages();
            if !with_files {
                action_export_deck_with_io(cx.model, deck, cx.handles.export_io, messages);
            } else if let Some(files) = cx.state.netlist.decks.reading_all(deck.id) {
                action_export_deck_files_with_io(cx.model, &files, cx.handles.export_io, messages);
            }
        }
        _ => cx.wb.outbox.push(if with_files {
            SourceRequest::ExportDeckFiles
        } else {
            SourceRequest::ExportDeck
        }),
    }
}

/// Whether the deck is the thing on screen.
fn netlist_page_on_screen(reads: &Reads<'_, SourceFeature>) -> bool {
    reads.wb.workspace == Workspace::Netlist
}

/// Why Go to definition, Find references, Rename symbol or Find symbol
/// (`command`) is greyed on the Netlist page: the deck's language features are off, or
/// there is no index of the text shown, said in that command's words.
/// `None` elsewhere, and while there is an index to read.
fn deck_index_refusal(reads: &Reads<'_, SourceFeature>, command: SourceCommand) -> Option<String> {
    if !netlist_page_on_screen(reads) {
        return None;
    }
    let none = match command {
        SourceCommand::GoToDefinition | SourceCommand::WorkspaceSymbols => {
            MessageId::NetlistSignatureNoIndex
        }
        _ => MessageId::NetlistFollowNoNames,
    };
    crate::workbench::documents::netlist_document::language::index_refusal(
        reads.model,
        &reads.state.netlist,
        reads.wb.messages(),
        none,
    )
}

/// Whether the deck's check found a problem it still stands by, counted
/// when the findings landed rather than on every frame.
fn deck_has_problems(reads: &Reads<'_, SourceFeature>) -> bool {
    let summary = reads.state.netlist.diagnostics.summary();
    summary.current_errors
        + summary.current_warnings
        + summary.current_information
        + summary.current_hints
        > 0
}

/// Whether the Design workspace is showing a schematic or a testbench.
fn schematic_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    reads.wb.workspace == Workspace::Design
        && matches!(
            reads.model.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
}

/// What the feature settles each frame before any surface draws.
impl SourceFeature {
    /// Settle, in this order: a project the last frame replaced starts the
    /// source editing over, a deck and the includes read away from the frame
    /// open, the
    /// Verilog-A import and compile that finished
    /// are taken, the compile a request asked for starts, where the open
    /// module's symbol stands is measured, what the checks of exported
    /// netlists found is recorded, and the verdict on a deck's run
    /// prepared away from the frame is taken, before the frame dispatches
    /// runs.
    pub fn poll(cx: &mut Cx<'_, Self>, ctx: &Context) {
        // A Generated netlist built away from the frame asks for the frame
        // that publishes it.
        cx.state.generated.wake_in(ctx);
        Self::reset_after_project_change(cx);
        // A deck read away from the frame opens on the first frame after the
        // read, whichever workspace is in front.
        if let Some(said) = crate::workbench::documents::deck_files::land_deck_read(
            cx.model,
            &mut cx.state.netlist,
            &mut cx.state.netlist_open_documents,
            cx.runs,
            false,
            cx.wb.messages(),
        ) {
            match said {
                Ok(said) => cx.wb.prompt(said),
                // A deck opened from disk is the shell's to report, which
                // made a project around it.
                Err(_) if cx.state.netlist.refused_open.is_some() => {}
                Err(refusal) => {
                    let title = cx.wb.messages().text(MessageId::NetlistDeckNotReadTitle);
                    cx.model.report_failure(title, refusal);
                }
            }
        }
        for refusal in crate::workbench::documents::deck_files::include_reads::land_include_reads(
            cx.model,
            &mut cx.state.netlist,
            &mut cx.state.netlist_open_documents,
            cx.runs,
            cx.wb.messages(),
        ) {
            let title = cx
                .wb
                .messages()
                .text(MessageId::NetlistIncludeNotOpenedTitle);
            cx.model.report_failure(title, refusal);
        }
        // A source import records intent and completes from the frame loop.
        // It was driven from nowhere once, so a requested import stayed
        // pending forever and blocked every later one.
        poll_veriloga_import(cx.model, &mut cx.state.source_editing, cx.wb);
        // A Verilog-A compile is published here for the same reason: its
        // result belongs to the bundle, not to whichever editor host happens
        // to be on screen when the worker answers.
        poll_veriloga_compile(cx.model, &mut cx.state.source_editing, cx.wb);
        crate::workbench::documents::source_editing::read_veriloga_files_when_due(
            cx.model,
            &mut cx.state.source_editing,
            ctx,
        );
        let deck = crate::workbench::slots::code::manual_deck_in(&cx.state.netlist);
        consume_veriloga_compile_request(cx.model, &mut cx.state.source_editing, deck, ctx);
        // Where the open module's symbol stands is measured here, once per
        // library revision, so neither the editor nor the inspector parses it.
        refresh_symbol_standing(
            &mut cx.state.source_editing.veriloga,
            &cx.model.library_manager,
            &cx.model.workspace.content.active_view,
            cx.model.workspace.content.active_view_type(),
        );
        refresh_undeclared_module(&mut cx.state.source_editing.veriloga, cx.model);
        crate::workbench::menu_bar::netlist_actions::land_export_model_checks(
            cx.model,
            &mut cx.state.export_checks,
            cx.wb.messages(),
        );
        if !cx.state.export_checks.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        deck_run::poll_deck_run(cx);
    }

    /// Bring the project's deck to the front of the Netlist page: the open
    /// deck, or else the project's first, read now or shown missing.
    pub fn show_project_deck(cx: &mut Cx<'_, Self>) {
        crate::workbench::documents::deck_files::show_project_deck(
            cx.model,
            &mut cx.state.netlist,
            &mut cx.state.netlist_open_documents,
            cx.runs,
            cx.wb.messages(),
        );
    }

    /// A project replaced since the last check starts source editing
    /// over, and the run prepared, or being prepared, for the old project is
    /// dropped.
    pub fn reset_after_project_change(cx: &mut Cx<'_, Self>) {
        let project_id = cx.model.workspace.content.project.id();
        if project_id == cx.own.project_id {
            return;
        }
        cx.own.project_id = project_id;
        cx.state.source_editing = Default::default();
        cx.handles.run_controller.clear_prepared_run();
        cx.runs.stop_preparing_deck(cx.handles.run_controller);
    }
}

/// What the source editing operations take, lent from the feature's
/// context.
impl SourceFeature {
    /// The source editing parts, lent from `cx` for one call.
    pub(in crate::workbench) fn workspace_parts<'c>(
        cx: &'c mut Cx<'_, Self>,
    ) -> SourceEditingParts<'c> {
        SourceEditingParts {
            code: &mut cx.state.source_editing,
            netlist: &mut cx.state.netlist,
            model: &mut *cx.model,
            wb: &mut *cx.wb,
            platform: &*cx.platform,
            runs: &mut *cx.runs,
            run_controller: &mut *cx.handles.run_controller,
            export_io: cx.handles.export_io,
        }
    }
}

/// The feature's dialog steps, each over the parts of the code slot it
/// owns. What a dialog's choice still needs of the whole application it
/// hands the shell, which the step answers as it returns.
impl SourceFeature {
    /// New Verilog-A device….
    fn render_new_veriloga_device_form(cx: &mut Cx<'_, Self>, ctx: &Context) {
        let messages = cx.wb.messages();
        if new_veriloga_device::render_new_veriloga_device_form(
            &mut cx.state.new_veriloga_device,
            cx.model,
            &messages,
            ctx,
        ) {
            cx.wb.outbox.push(SourceRequest::CreateVerilogADevice);
        }
    }

    /// Build settings.
    fn render_veriloga_build_settings(cx: &mut Cx<'_, Self>, ctx: &Context) {
        let messages = cx.wb.messages();
        if let Some(compile) = veriloga_build_settings::render_veriloga_build_settings(
            &mut cx.state.veriloga_build_settings,
            cx.model,
            &messages,
            ctx,
        ) {
            cx.wb
                .outbox
                .push(SourceRequest::SaveVerilogABuildSettings { compile });
        }
    }

    /// Import Verilog/Verilog-A/AMS….
    fn render_veriloga_import_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        let messages = cx.wb.messages();
        if veriloga_import::render_veriloga_import_dialog(
            &mut cx.state.source_editing.veriloga,
            cx.model,
            &messages,
            ctx,
        ) {
            cx.wb.outbox.push(SourceRequest::ImportVerilogACells);
        }
    }

    /// The source document dialogs: the open file transaction's form, else
    /// Include folders.
    fn render_source_document_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        let code = &mut *cx.state;
        if let Some(request) = source_document::render_source_document_dialog(
            &mut code.source_editing,
            &mut code.netlist,
            cx.model,
            cx.wb,
            cx.platform,
            ctx,
        ) {
            cx.wb.outbox.push(SourceRequest::SourceDocument(request));
        }
    }

    /// Rename symbol…: the deck's, while one is open, else a source
    /// bundle's.
    fn render_rename_symbol_form(cx: &mut Cx<'_, Self>, ctx: &Context) {
        if cx.state.deck_rename.is_some() {
            source_language_tools::render_deck_rename_form(cx, ctx);
            return;
        }
        if source_language_tools::render_rename_symbol_form(
            &mut cx.state.source_editing,
            cx.model,
            cx.platform,
            ctx,
            cx.wb.messages(),
        ) {
            cx.wb.outbox.push(SourceRequest::CommitSymbolRename);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
