//! The code toolbars: the Verilog-A cell view's build and source tools, the
//! Netlist workspace's, and the way from a deck project's Simulate page to
//! its deck.
//!
//! They are the source feature's toolbars, drawn in its context. Each group
//! asks what the source editor shows at the point it draws, after any tool
//! to its left has run.

use crate::state::command_catalog::CommandKey;
use crate::workbench::chrome::toolbar::{explicit_label_width, toolbar_icon_button_size};
use crate::workbench::code::SourceFeature;
use crate::workbench::code::commands::SourceCommand;
use crate::workbench::design_system::{WorkbenchIcon, icon_button, labeled_icon_button_sized};
use crate::workbench::documents::netlist_document::NetlistTab;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::{
    Cx, Reads, ToolbarControl, ToolbarEntry, ToolbarIcon, ToolbarId, ToolbarTool,
};
use crate::workbench::layout::LayoutSpec;

/// The toolbar of an open Verilog-A cell view.
pub const VERILOGA_TOOLBAR: ToolbarId = ToolbarId::new("code.veriloga");
/// The toolbar of the Netlist workspace.
pub const NETLIST_TOOLBAR: ToolbarId = ToolbarId::new("code.netlist");
/// The toolbar of a deck project's Simulate page.
pub const DECK_SETUP_TOOLBAR: ToolbarId = ToolbarId::new("code.deck-setup");

/// Every toolbar the source feature registers.
pub const TOOLBARS: &[(ToolbarId, &[ToolbarEntry<SourceFeature>])] = &[
    (VERILOGA_TOOLBAR, VERILOGA),
    (NETLIST_TOOLBAR, NETLIST),
    (DECK_SETUP_TOOLBAR, DECK_SETUP),
];

/// A command drawn as a labelled button.
const fn labelled(
    key: CommandKey,
    icon: WorkbenchIcon,
    label: &'static str,
) -> ToolbarEntry<SourceFeature> {
    ToolbarEntry::Tool(ToolbarTool { key, icon, label })
}

/// A command drawn as an icon, named by its own label and pressed as its
/// own check mark says.
const fn icon(key: CommandKey, icon: WorkbenchIcon) -> ToolbarEntry<SourceFeature> {
    ToolbarEntry::Icon(ToolbarIcon {
        key,
        icon,
        label: None,
        pressed: None,
    })
}

/// Toolbar of an open Verilog-A cell view.
///
/// Compile, the way to the cell's symbol and the way to place the device in
/// a schematic, then the build settings Compile reads, then the source
/// tools, Format first. Compile comes first: on a phone it is the one tool
/// the row keeps, and the symbol heads More tools. Build settings, Format
/// and every source tool are in the command palette as well, and Format in
/// the editor's own menu. A schematic's placement and transform tools have
/// nothing to act on here.
const VERILOGA: &[ToolbarEntry<SourceFeature>] = &[
    // The control is Cancel until the compile finishes, as Run is Stop.
    // Compile is asked first: Cancel ends the compile as it is pressed, and
    // asked first it would leave Compile to draw beside it for that frame.
    ToolbarEntry::Only(
        no_compile_pending,
        &[labelled(
            SourceCommand::CompileVerilogA.key(),
            WorkbenchIcon::Run,
            "Compile Verilog-A/AMS",
        )],
    ),
    ToolbarEntry::Only(
        compile_pending,
        &[labelled(
            SourceCommand::CancelVerilogACompile.key(),
            WorkbenchIcon::Stop,
            "Cancel Verilog-A/AMS compile",
        )],
    ),
    labelled(
        SourceCommand::VerilogAOpenSymbol.key(),
        WorkbenchIcon::Instance,
        "Open symbol",
    ),
    // Behind More tools, the command alone, which places where it names.
    ToolbarEntry::Control(ToolbarControl {
        show: veriloga_place_tool,
        overflow: Some(ToolbarIcon {
            key: SourceCommand::VerilogAPlace.key(),
            icon: WorkbenchIcon::Place,
            label: None,
            pressed: None,
        }),
    }),
    icon(
        SourceCommand::VerilogABuildSettings.key(),
        WorkbenchIcon::Sliders,
    ),
    ToolbarEntry::Separator,
    ToolbarEntry::Control(ToolbarControl {
        show: veriloga_format_tool,
        overflow: None,
    }),
    icon(SourceCommand::FindCodeDocument.key(), WorkbenchIcon::Search),
];

/// Whether the module in front is compiling or waiting to.
fn compile_pending(reads: &Reads<'_, SourceFeature>) -> bool {
    crate::workbench::documents::source_editing::front_veriloga_module(reads.model)
        .is_some_and(|key| reads.state.source_editing.veriloga.compiles.compiling(&key))
}

fn no_compile_pending(reads: &Reads<'_, SourceFeature>) -> bool {
    !compile_pending(reads)
}

/// Place in <schematic>, named by the schematic it places the device in
/// front in and drawn as Open symbol beside it is, then a caret whose menu
/// lists the other open schematics; a pick places the device there. Both
/// are greyed, saying why on hover, while there is nothing to place or
/// nowhere to place it, and the caret while no other schematic is open.
fn veriloga_place_tool(cx: &mut Cx<'_, SourceFeature>, ui: &mut egui::Ui, layout: LayoutSpec) {
    use crate::workbench::app::actions::veriloga_placement::{
        front_veriloga_device, other_placement_targets, veriloga_placement_refusal,
        veriloga_placement_target,
    };

    let veriloga = &cx.state.source_editing.veriloga;
    let Some(device) = front_veriloga_device(cx.model, veriloga) else {
        return;
    };
    let refusal = veriloga_placement_refusal(cx.model, veriloga, &device)
        .map(|refusal| refusal.sentence(&device.view));
    let target = veriloga_placement_target(cx.model, &device);
    let others = other_placement_targets(cx.model, &device, target.as_ref());
    let label = crate::workbench::code::veriloga_place_label(cx.model, veriloga, cx.wb.messages());
    let caret_refusal = refusal
        .clone()
        .or_else(|| others.is_empty().then(|| NO_OTHER_SCHEMATIC.to_owned()));
    let (place, caret) = ui
        .scope(|ui| {
            // The caret sits against the button it belongs to.
            ui.spacing_mut().item_spacing.x = 0.0;
            let place = ui
                .add_enabled_ui(refusal.is_none(), |ui| {
                    if layout.toolbar_labels {
                        labeled_icon_button_sized(
                            ui,
                            WorkbenchIcon::Place,
                            label,
                            false,
                            explicit_label_width(ui, label, false),
                            layout.toolbar_control_height,
                        )
                    } else {
                        icon_button(
                            ui,
                            WorkbenchIcon::Place,
                            label,
                            false,
                            toolbar_icon_button_size(layout),
                        )
                    }
                })
                .inner;
            let caret = ui
                .add_enabled_ui(caret_refusal.is_none(), |ui| {
                    place_caret(ui, layout.toolbar_control_height)
                })
                .inner;
            (place, caret)
        })
        .inner;
    let place = match &refusal {
        Some(reason) => place.on_disabled_hover_text(reason),
        None => place,
    };
    let caret = match &caret_refusal {
        Some(reason) => caret.on_disabled_hover_text(reason),
        None => caret,
    };
    let mut picked = None;
    crate::ui::widgets::menu_popup(&caret).show(|ui| {
        for other in &others {
            if ui.button(&other.cell).clicked() {
                picked = Some(other.clone());
                ui.close();
            }
        }
    });
    let placed = if place.clicked() {
        cx.execute(SourceCommand::VerilogAPlace.key());
        true
    } else if let Some(target) = picked {
        if let Err(refusal) =
            crate::workbench::surfaces::veriloga::place_veriloga_device(cx, Some(target))
        {
            cx.wb.prompt_warning(refusal.sentence(&device.view));
        }
        true
    } else {
        false
    };
    if placed {
        // The keyboard goes back to the canvas for its single keys.
        place.surrender_focus();
        caret.surrender_focus();
        rspice_app_workbench::workbench::app_state::session::shortcuts::return_engineering_canvas_focus(
            ui.ctx(),
        );
    }
}

/// What the caret beside Place in <schematic> is called, on hover and to a
/// screen reader.
const PLACE_ELSEWHERE: &str = "Place in another schematic";

/// Why the caret beside Place in <schematic> is greyed when Place is not.
const NO_OTHER_SCHEMATIC: &str = "No other schematic is open.";

/// How wide the caret beside Place in <schematic> is.
const PLACE_CARET_WIDTH: f32 = 16.0;

/// The caret beside Place in <schematic>: a chevron, flat as the button it
/// follows, that opens the other schematics.
fn place_caret(ui: &mut egui::Ui, height: f32) -> egui::Response {
    let t = crate::ui::tokens::Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(PLACE_CARET_WIDTH, height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), PLACE_ELSEWHERE)
    });
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        if enabled && (open || response.hovered()) {
            ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
        }
        WorkbenchIcon::ChevronDown.paint(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(12.0)),
            if enabled {
                t.color.text_dim
            } else {
                t.color.text_faint
            },
        );
        crate::ui::theme::paint_focus_ring_outset(ui, &response, rect);
    }
    response.on_hover_text(PLACE_ELSEWHERE)
}

/// Format the source the editor is showing.
///
/// Formatting is the editor's own transaction — it is parse-gated and lands
/// as a reviewable document action — so the tool hands the request to the
/// visible editor rather than rewriting text itself. Offered only when that
/// file may be edited.
fn veriloga_format_tool(cx: &mut Cx<'_, SourceFeature>, ui: &mut egui::Ui, layout: LayoutSpec) {
    use crate::workbench::documents::source_editing;

    let code = &cx.state.source_editing;
    let editor = source_editing::selected_veriloga_editor_snapshot_in(cx.model, code)
        .ok()
        .filter(|snapshot| {
            source_editing::source_bundle_document_is_editable_in(
                cx.model,
                cx.platform,
                snapshot.bundle_id(),
                snapshot.active_path(),
            )
        })
        .map(|snapshot| {
            source_editing::source_editor_id(snapshot.bundle_id(), snapshot.active_path())
        });
    let response = ui
        .add_enabled_ui(editor.is_some(), |ui| {
            icon_button(
                ui,
                WorkbenchIcon::Format,
                &cx.wb
                    .messages()
                    .text(crate::workbench::MessageId::NetlistFormatDocument),
                false,
                toolbar_icon_button_size(layout),
            )
        })
        .inner;
    if response.clicked()
        && let Some(editor) = editor
    {
        crate::workbench::text_editor::text_editor_commands::queue_format_document(
            ui.ctx(),
            editor,
        );
    }
}

/// The Netlist workspace's toolbar follows the tab in front, with only the
/// verbs that tab has: the generated netlist makes a new deck, is exported
/// and compared with an earlier build; a deck is saved, saved elsewhere
/// when it is a file, exported and compared; an include of a deck is saved.
/// A deck whose file is missing shows its Save and Export, unavailable until
/// the file is found. A run's input and a comparison are only read.
///
/// Find is deliberately absent: the page's own toolbar sits directly under
/// this one and owns it.
/// Toolbar of a deck project's Simulate page: the deck, in front of the
/// Netlist workspace, where it is changed. Running it is the run control's,
/// which reads Run there, as it does for a plan.
const DECK_SETUP: &[ToolbarEntry<SourceFeature>] = &[labelled(
    ids::SHOW_RUN_DECK,
    WorkbenchIcon::Netlist,
    "Open in Netlist",
)];

const NETLIST: &[ToolbarEntry<SourceFeature>] = &[
    ToolbarEntry::Only(
        generated_netlist_in_front,
        &[
            labelled(
                SourceCommand::SaveNetlistAsDeck.key(),
                WorkbenchIcon::Save,
                "New deck from netlist",
            ),
            labelled(
                SourceCommand::ExportNetlist.key(),
                WorkbenchIcon::Export,
                "Export netlist",
            ),
            // Compare, as a deck's is: the list it opens says what it is
            // compared with.
            labelled(
                SourceCommand::CompareGeneratedRevisions.key(),
                WorkbenchIcon::Compare,
                "Compare",
            ),
        ],
    ),
    ToolbarEntry::Only(
        deck_in_front,
        &[
            labelled(ids::SAVE, WorkbenchIcon::Save, "Save deck"),
            ToolbarEntry::Only(
                deck_file_in_front,
                &[labelled(
                    SourceCommand::SaveDeckAs.key(),
                    WorkbenchIcon::Save,
                    "Save deck as",
                )],
            ),
            labelled(
                SourceCommand::ExportDeck.key(),
                WorkbenchIcon::Export,
                "Export deck",
            ),
            ToolbarEntry::Control(ToolbarControl {
                show: compare_deck_menu,
                overflow: None,
            }),
        ],
    ),
    ToolbarEntry::Only(
        missing_deck_in_front,
        &[
            ToolbarEntry::Control(ToolbarControl {
                show: missing_deck_save,
                overflow: None,
            }),
            labelled(
                SourceCommand::ExportDeck.key(),
                WorkbenchIcon::Export,
                "Export deck",
            ),
        ],
    ),
    ToolbarEntry::Only(
        include_of_deck_in_front,
        &[labelled(ids::SAVE, WorkbenchIcon::Save, "Save include")],
    ),
];

/// The generated netlist's tab, or an include of it, is in front: with every
/// tab closed the page has no document and the toolbar no verbs.
fn generated_netlist_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    let netlist = &reads.state.netlist;
    netlist.front.shows_generated() && !netlist.shows_nothing()
}

/// The open deck is in front.
fn deck_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    let netlist = &reads.state.netlist;
    matches!(netlist.front, NetlistTab::Deck(id) if netlist.decks.contains(id))
}

/// A deck that is not open is in front: its file is missing, and the page
/// stands in its missing state.
pub(super) fn missing_deck_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    matches!(reads.state.netlist.front, NetlistTab::Deck(_)) && !deck_in_front(reads)
}

/// Save deck, drawn as its tool is and unavailable, saying on hover that the
/// deck's file is not where the project says. Save is the project's command,
/// which would save the project here: the deck in front has nothing to save.
fn missing_deck_save(cx: &mut Cx<'_, SourceFeature>, ui: &mut egui::Ui, layout: LayoutSpec) {
    use crate::workbench::MessageId;

    let (icon, label) = (
        WorkbenchIcon::Save,
        cx.wb.messages().text(MessageId::NetlistSaveDeck),
    );
    let reason =
        crate::workbench::documents::deck_files::missing_deck_in_front(cx.model, &cx.state.netlist)
            .map(|missing| {
                cx.wb.messages().format(
                    MessageId::NetlistDeckMissing,
                    &[
                        ("name", &missing.name),
                        (
                            "path",
                            &crate::workbench::documents::deck_files::path_text(&missing.path),
                        ),
                    ],
                )
            })
            .unwrap_or_default();
    let response = ui.add_enabled_ui(false, |ui| {
        if layout.toolbar_labels {
            labeled_icon_button_sized(
                ui,
                icon,
                &label,
                false,
                explicit_label_width(ui, &label, false),
                layout.toolbar_control_height,
            )
        } else {
            icon_button(ui, icon, &label, false, toolbar_icon_button_size(layout))
        }
    });
    let _ = response.inner.on_disabled_hover_text(reason);
}

/// A deck that is a file is in front: Save deck as writes it elsewhere. A
/// deck the project keeps as text, as every deck in the browser is, has no
/// file to write elsewhere.
fn deck_file_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    cfg!(not(target_arch = "wasm32"))
        && reads
            .state
            .netlist
            .front_deck()
            .is_some_and(|deck| !deck.is_stored())
}

fn include_of_deck_in_front(reads: &Reads<'_, SourceFeature>) -> bool {
    matches!(
        reads.state.netlist.front,
        NetlistTab::Include { deck: Some(_), .. }
    )
}

/// Compare the deck in front: a menu of the texts it can be compared with,
/// its file on disk, the last run's input and the generated netlist, each
/// disabled with the reason when there is nothing to compare it with. The
/// comparison opens on a tab of its own.
fn compare_deck_menu(cx: &mut Cx<'_, SourceFeature>, ui: &mut egui::Ui, layout: LayoutSpec) {
    use crate::workbench::MessageId;
    use crate::workbench::documents::netlist_document::{self, CompareSide};

    let Some(deck) = cx.state.netlist.front_deck() else {
        return;
    };
    let id = deck.id;
    let messages = cx.wb.messages();
    // A deck the project keeps as text has no file; nor has any deck in
    // the browser, which keeps them all.
    let on_disk = !deck.is_stored() && cfg!(not(target_arch = "wasm32"));
    let last_run = cx.runs.manual_run.last_of(id).map(|last| last.run);
    let generated = cx.model.netlist_artifacts.generated_document.is_some();
    let label = messages.text(MessageId::NetlistCompareMenu);
    let response = if layout.toolbar_labels {
        // The label, then a chevron saying the button opens a menu.
        let response = labeled_icon_button_sized(
            ui,
            WorkbenchIcon::Compare,
            &label,
            false,
            explicit_label_width(ui, &label, false) + COMPARE_CHEVRON_WIDTH,
            layout.toolbar_control_height,
        );
        let t = crate::ui::tokens::Tokens::get(ui.ctx());
        WorkbenchIcon::ChevronDown.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(
                    response.rect.right() - COMPARE_CHEVRON_WIDTH / 2.0 - 4.0,
                    response.rect.center().y,
                ),
                egui::Vec2::splat(12.0),
            ),
            t.color.text_dim,
        );
        response
    } else {
        icon_button(
            ui,
            WorkbenchIcon::Compare,
            &label,
            false,
            toolbar_icon_button_size(layout),
        )
    };
    let mut chosen = None;
    crate::ui::widgets::menu_popup(&response).show(|ui| {
        let mut row = |ui: &mut egui::Ui, text: String, why: MessageId, sides| {
            if ui
                .add_enabled(Option::is_some(&sides), egui::Button::new(text))
                .on_disabled_hover_text(messages.text(why))
                .clicked()
            {
                chosen = sides;
                ui.close();
            }
        };
        row(
            ui,
            messages.text(MessageId::NetlistCompareWithDisk),
            MessageId::NetlistCompareKeptInProject,
            on_disk.then_some((CompareSide::DiskFile(id), CompareSide::Deck(id))),
        );
        row(
            ui,
            last_run.map_or_else(
                || messages.text(MessageId::NetlistCompareWithLastRun),
                |run| {
                    messages.format(
                        MessageId::NetlistCompareWithRun,
                        &[("run", &run.to_string())],
                    )
                },
            ),
            MessageId::NetlistCompareNoRun,
            last_run.map(|run| (CompareSide::RunInput(run), CompareSide::Deck(id))),
        );
        row(
            ui,
            messages.text(MessageId::NetlistCompareWithGenerated),
            MessageId::NetlistCompareNoGenerated,
            generated.then_some((CompareSide::Deck(id), CompareSide::Generated)),
        );
    });
    if let Some((left, right)) = chosen
        && let Err(error) = netlist_document::compare(
            cx.model,
            &mut cx.state.netlist,
            cx.runs,
            left,
            right,
            cx.wb.messages(),
        )
    {
        let title = cx
            .wb
            .messages()
            .text(MessageId::NetlistDecksNotComparedTitle);
        cx.model.report_failure(title, error);
    }
}

/// Room a menu's chevron takes after the Compare button's label.
const COMPARE_CHEVRON_WIDTH: f32 = 14.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::framework::feature::FeatureRegistry;

    /// The source feature registers each toolbar once, and both toolbars the
    /// shell's lane chooses (an open Verilog-A cell view's and the Netlist
    /// workspace's) are ones it registered.
    #[test]
    fn every_code_toolbar_the_shell_chooses_is_registered_once() {
        assert_eq!(
            FeatureRegistry::<SourceFeature>::build()
                .validate_toolbars([VERILOGA_TOOLBAR, NETLIST_TOOLBAR]),
            Ok(())
        );
    }
}
