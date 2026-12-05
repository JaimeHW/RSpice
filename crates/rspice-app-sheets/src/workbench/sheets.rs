//! The sheets feature: the drawing sheet a schematic is drawn on, its
//! properties, formats and sizes, and the sheets of one drawing.
//!
//! Its commands and its dialogs run in a [`Cx`] over the feature's own dialog
//! state, the model and the session. Whatever the open drawing is, the model
//! answers; design's review markers, which the format manager's previews and
//! the overflow review show, are read through the
//! [`DesignPort`](crate::workbench::framework::feature::DesignPort).

pub mod commands;

use egui::Context;

use crate::state::ViewType;
use crate::workbench::app::dialogs::delete_sheet::render_delete_sheet_confirmation;
use crate::workbench::app::dialogs::drawing_sheet_defaults::render_drawing_sheet_defaults_dialog;
use crate::workbench::app::dialogs::drawing_sheet_overflow::{
    OverflowFollowUp, render_drawing_sheet_overflow_dialog,
};
use crate::workbench::app::dialogs::drawing_sheet_presets::PresetDialogs;
use crate::workbench::app::dialogs::drawing_sheet_support::render_drawing_sheet_support_dialogs;
use crate::workbench::app::drawing_sheet_edit::drawing_sheet_editable;
use crate::workbench::app::sheets as sheet_actions;
use crate::workbench::app::{open_drawing_sheet_defaults, open_sheet_format_manager};
use crate::workbench::app_state::Model;
use crate::workbench::chrome::sheet_strip::{self, SheetStrip};
use crate::workbench::docks::inspector::design::sheet::{
    SheetInspector, commit_pending_sheet_text, focus_title_field, sheet_panel,
};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec, ids};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureInspector, FeatureRegistry, Reads, Session,
};
use crate::workbench::framework::requests::{PrintActiveView, RevealSheetSection, SheetRequest};
use crate::workbench::layout::LayoutSpec;
use crate::workbench::slots::SheetsState;
use crate::workbench::state::{WorkbenchSession, Workspace};

use commands::SheetsCommand;

/// The sheets feature.
pub struct SheetsFeature;

impl Feature for SheetsFeature {
    type State = SheetsState;
    type Session = WorkbenchSession;
    type Handles = crate::workbench::framework::feature::NoHandles;

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<SheetsCommand>();
        registry.dialogs(DIALOGS);
        registry.inspector(FeatureInspector {
            show: |cx, ui| {
                // Another feature showed the sheet's properties and asked for
                // the section; it is brought into view as it draws.
                if let Some(reveal) = cx.wb.outbox().take::<RevealSheetSection>() {
                    cx.state.reveal_sheet_section = true;
                    if let Some(field) = reveal.focus {
                        focus_title_field(ui.ctx(), field);
                    }
                }
                sheet_panel(
                    ui,
                    SheetInspector {
                        model: cx.model,
                        workbench: cx.wb,
                        reveal_sheet_section: &mut cx.state.reveal_sheet_section,
                    },
                );
            },
            commit_pending_edit: |cx, ctx| commit_pending_sheet_text(ctx, cx.model, cx.wb),
        });
    }
}

impl SheetsFeature {
    /// Draw the sheet strip beneath the document row: the shell's frame
    /// calls this in the step that allocates the strip.
    pub fn show_sheet_strip(cx: &mut Cx<'_, Self>, root: &mut egui::Ui, layout: LayoutSpec) {
        sheet_strip::show(
            root,
            SheetStrip {
                model: cx.model,
                workbench: cx.wb,
                reveal_sheet_section: &mut cx.state.reveal_sheet_section,
                pending_delete: &mut cx.state.delete_sheet,
                gesture: &mut cx.peers,
            },
            layout,
        );
    }

    /// Carry out what the design navigator's Sheets rail or the canvas path
    /// chip asked of one sheet, through the actions Design > Sheet runs:
    /// each states its own outcome, and a delete of a sheet that holds
    /// objects waits for its confirmation.
    pub fn answer_sheet_request(cx: &mut Cx<'_, Self>, request: SheetRequest) {
        let _ = match request {
            SheetRequest::Open(id) => {
                sheet_actions::activate_sheet(cx.model, cx.wb, &mut cx.peers, id)
            }
            SheetRequest::NewAfter(id) => {
                sheet_actions::new_sheet_after(cx.model, cx.wb, &mut cx.peers, Some(id))
            }
            SheetRequest::Rename { sheet, name } => {
                sheet_actions::rename_sheet(cx.model, cx.wb, sheet, name)
            }
            SheetRequest::Move { sheet, to_index } => {
                let last = sheet_count(cx.model).saturating_sub(1);
                sheet_actions::move_sheet(cx.model, cx.wb, sheet, to_index.min(last))
            }
            SheetRequest::MoveSelectionTo(id) => {
                sheet_actions::move_selection_to_sheet(cx.model, cx.wb, id)
            }
            SheetRequest::Delete(id) => {
                sheet_actions::delete_sheet(&mut cx.state.delete_sheet, cx.model, cx.wb, id)
            }
        };
    }
}

/// The dialog steps the feature draws, each under the key the shell's dialog
/// order lists it by.
const DIALOGS: &[FeatureDialog<SheetsFeature>] = &[
    FeatureDialog {
        key: DialogKey("sheets.drawing_sheet_overflow"),
        is_open: |sheets| sheets.drawing_sheet_overflow_open,
        render: render_overflow_review,
    },
    FeatureDialog {
        key: DialogKey("sheets.delete_sheet"),
        is_open: |sheets| sheets.delete_sheet.is_some(),
        render: |cx, ctx| {
            render_delete_sheet_confirmation(ctx, &mut cx.state.delete_sheet, cx.model, cx.wb);
        },
    },
    FeatureDialog {
        key: DialogKey("sheets.drawing_sheet_defaults"),
        is_open: |sheets| sheets.drawing_sheet_defaults.open,
        render: |cx, ctx| {
            render_drawing_sheet_defaults_dialog(
                ctx,
                &mut cx.state.drawing_sheet_defaults,
                &mut cx.state.drawing_sheet_presets,
                cx.model,
                cx.wb,
            );
        },
    },
    FeatureDialog {
        key: DialogKey("sheets.drawing_sheet_presets"),
        is_open: |sheets| sheets.drawing_sheet_presets.any_open(),
        render: |cx, ctx| {
            PresetDialogs {
                dialogs: &mut cx.state.drawing_sheet_presets,
                model: cx.model,
                workbench: cx.wb,
                reveal_sheet_section: &mut cx.state.reveal_sheet_section,
            }
            .render(ctx);
        },
    },
    FeatureDialog {
        key: DialogKey("sheets.drawing_sheet_support"),
        is_open: |sheets| sheets.drawing_sheet_support.any_open(),
        render: |cx, ctx| {
            render_drawing_sheet_support_dialogs(
                ctx,
                &mut cx.state.drawing_sheet_support,
                cx.model,
                cx.wb,
                &mut cx.state.reveal_sheet_section,
            );
        },
    },
];

/// The overflow review, and the step it hands on: the sheet's properties, or
/// the print workflow, which opens straight after the review is drawn.
fn render_overflow_review(cx: &mut Cx<'_, SheetsFeature>, ctx: &Context) {
    let review_markers = cx.peers.design().review_markers();
    match render_drawing_sheet_overflow_dialog(
        ctx,
        &mut cx.state.drawing_sheet_overflow_open,
        cx.model,
        review_markers,
    ) {
        Some(OverflowFollowUp::SheetProperties) => reveal_sheet_properties(cx),
        Some(OverflowFollowUp::Print) => cx.wb.outbox().push(PrintActiveView),
        None => {}
    }
}

/// Show the open sheet's properties in the inspector.
fn reveal_sheet_properties(cx: &mut Cx<'_, SheetsFeature>) {
    sheet_actions::reveal_sheet_properties_on(cx.model, cx.wb, &mut cx.state.reveal_sheet_section);
}

/// Whether the design workspace shows a schematic or testbench editor: where
/// the sheets of a drawing are paged and authored. A project opened from a
/// deck that has no schematic drawn shows none.
pub(crate) fn schematic_editor_open(workbench: &WorkbenchSession, model: &Model) -> bool {
    workbench.workspace == Workspace::Design
        && matches!(
            model.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
        && !model.is_netlist_first_without_schematic()
}

/// How many sheets the open drawing has. A drawing with no sheet catalog is
/// one sheet drawn without one, and counts none here.
pub fn sheet_count(model: &Model) -> usize {
    model
        .active_sheet_catalog()
        .map_or(0, |catalog| catalog.sheets().len())
}

/// The refusal a command gives when nothing more specific applies.
const UNAVAILABLE: CommandAvailability =
    CommandAvailability::Disabled("command is unavailable in this context");

/// `Available` when `enabled` holds, `refusal` otherwise.
fn available_or(enabled: bool, refusal: CommandAvailability) -> CommandAvailability {
    if enabled {
        CommandAvailability::Available
    } else {
        refusal
    }
}

impl CommandSet for SheetsCommand {
    type Feature = SheetsFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    fn availability(self, reads: &Reads<'_, SheetsFeature>) -> CommandAvailability {
        let (state, model, workbench) = (reads.state, reads.model, reads.wb);
        let read_only = model.schematic_edit_read_only();
        let editor = schematic_editor_open(workbench, model);
        let editable =
            drawing_sheet_editable(workbench, model) && !model.is_netlist_first_without_schematic();
        match self {
            Self::SheetProperties => available_or(
                editable,
                if read_only {
                    CommandAvailability::Disabled("the active schematic is read-only")
                } else {
                    CommandAvailability::Disabled(
                        "open an editable schematic or testbench drawing sheet",
                    )
                },
            ),
            // A drawing with no sheet catalog yet is offered too: managing
            // its format is the first use, which creates the catalog.
            Self::SheetFormatManager => {
                let manager_open = state.drawing_sheet_support.manager.open;
                available_or(
                    editable && !read_only && !manager_open,
                    if read_only {
                        CommandAvailability::Disabled("the active schematic is read-only")
                    } else if !editable {
                        CommandAvailability::Disabled(
                            "open an editable schematic or testbench drawing sheet",
                        )
                    } else if manager_open {
                        CommandAvailability::Disabled("Sheet Format Manager is already open")
                    } else {
                        UNAVAILABLE
                    },
                )
            }

            Self::SheetDefaults => {
                available_or(editable && !state.drawing_sheet_defaults.open, UNAVAILABLE)
            }
            Self::DrawingSheetLayers => available_or(editor, UNAVAILABLE),
            // Sheet navigation is offered only where there is a second sheet
            // to reach. A drawing with no sheet catalog is one sheet, and a
            // new sheet there creates the catalog.
            Self::NextSheet | Self::PreviousSheet => available_or(
                editor && sheet_count(model) > 1,
                if editor {
                    CommandAvailability::Disabled("the active cell view has a single sheet")
                } else {
                    CommandAvailability::Disabled("open a schematic or testbench")
                },
            ),
            Self::NewSheet | Self::DuplicateSheet | Self::DeleteSheet => {
                let enabled =
                    editor && !read_only && (self != Self::DeleteSheet || sheet_count(model) > 1);
                available_or(
                    enabled,
                    if !editor {
                        CommandAvailability::Disabled("open an editable schematic or testbench")
                    } else if read_only {
                        CommandAvailability::Disabled("the active schematic is read-only")
                    } else {
                        CommandAvailability::Disabled("the active cell view has a single sheet")
                    },
                )
            }
        }
    }

    fn execute(self, cx: &mut Cx<'_, SheetsFeature>) {
        match self {
            // Sheet properties and custom sheet sizes are disabled whenever
            // they would refuse, so a refusal here needs no words.
            Self::SheetProperties => reveal_sheet_properties(cx),
            Self::SheetFormatManager => {
                let review_markers = cx.peers.design().review_markers();
                if let Err(error) = open_sheet_format_manager(
                    &mut cx.state.drawing_sheet_support,
                    cx.model,
                    cx.wb,
                    review_markers,
                    &mut cx.peers,
                ) {
                    cx.wb.prompt(error);
                }
            }

            Self::SheetDefaults => {
                open_drawing_sheet_defaults(&mut cx.state.drawing_sheet_defaults, cx.model);
            }
            // The sheet's layers are part of the drawing's one display
            // options dialog, which is design's.
            Self::DrawingSheetLayers => cx.execute(ids::VISIBILITY_OPTIONS),
            // Each of these reports its own outcome, including the catalog's
            // refusal text, so the result is never discarded.
            Self::NextSheet => {
                let _ = sheet_actions::next_sheet(cx.model, cx.wb, &mut cx.peers);
            }
            Self::PreviousSheet => {
                let _ = sheet_actions::previous_sheet(cx.model, cx.wb, &mut cx.peers);
            }
            Self::NewSheet => {
                let _ = sheet_actions::new_sheet(cx.model, cx.wb, &mut cx.peers);
            }
            Self::DuplicateSheet => {
                let active = cx.model.active_sheet_id();
                let _ = sheet_actions::duplicate_sheet(cx.model, cx.wb, &mut cx.peers, active);
            }
            Self::DeleteSheet => {
                if let Some(id) = cx.model.active_sheet_id() {
                    let _ = sheet_actions::delete_sheet(
                        &mut cx.state.delete_sheet,
                        cx.model,
                        cx.wb,
                        id,
                    );
                }
            }
        }
    }
}
