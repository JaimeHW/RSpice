//! The source document dialogs: Include folders over a deck, and
//! the file forms a Verilog-A file's menu on the Files rail opens.
//!
//! A Verilog-A file's operations are its row's on the Files rail; each opens
//! its own form or dialog, and what they write is carried out here, by the
//! shell, once the dialog that asked has drawn.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use egui::{Context, Ui};

use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Button, DIALOG_BODY_INSET, Dialog, DialogChoice, DialogInitialFocus, DialogSize, IconButton,
    PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, control_height, name_control,
    paint_problem_mark,
};
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::code::commands::SourceDocumentRequest;
use crate::workbench::design_system::inspector::muted_inspector_copy;
use crate::workbench::design_system::{
    PANEL_INSET, panel_body, property_row_height, section_block_gap,
};
use crate::workbench::documents::netlist_document::NetlistDocumentState;
use crate::workbench::documents::source_editing::{self, SourceEditingParts, SourceEditingState};
use crate::workbench::state::{WorkbenchSession, Workspace};
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_workbench::workbench::framework::folder_presence::{
    FolderPresence, folder_presence,
};

/// The gap between the add row's field and its buttons, and between a
/// folder row's state and its actions.
const CONTROL_GAP: f32 = 6.0;

/// The shell's `open_source_document_dialog`, over the workspace in front, the model,
/// the source editing state, the netlist editor's state and the
/// platform's state. Only a deck has the dialog: a Verilog-A file's
/// operations are on its row of the Files rail.
pub fn open_source_document_dialog_in(
    workspace: Workspace,
    model: &Model,
    code: &mut SourceEditingState,
    netlist: &NetlistDocumentState,
    platform: &PlatformState,
    messages: MessageCatalog,
) -> Result<(), String> {
    if let Some(refusal) =
        source_document_dialog_refusal(workspace, model, netlist, platform, messages)
    {
        return Err(refusal);
    }
    code.source_document_dialog = true;
    Ok(())
}

/// Why Include folders cannot open, as its greyed controls say it
/// and its press would: it is the Netlist workspace's, a project's, and a
/// deck's. `None` when it can.
pub fn source_document_dialog_refusal(
    workspace: Workspace,
    model: &Model,
    netlist: &NetlistDocumentState,
    platform: &PlatformState,
    messages: MessageCatalog,
) -> Option<String> {
    if workspace != Workspace::Netlist {
        return Some(messages.text(MessageId::NetlistManageNeedsDeck));
    }
    if !platform.project_lifecycle.is_open() {
        return Some(messages.text(MessageId::NetlistManageNeedsProject));
    }
    generated_deck_refusal(model, netlist).map(|refusal| messages.text(refusal))
}

/// Why the netlist page has no source document to manage: the deck on it is
/// generated from the schematic and read-only, and no deck is open.
pub(crate) fn generated_deck_refusal(
    _model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<MessageId> {
    netlist
        .front_deck()
        .is_none()
        .then_some(MessageId::NetlistManageGenerated)
}

pub(in crate::workbench) fn leaf_name(logical_path: &str) -> String {
    logical_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(logical_path)
        .to_owned()
}

/// Close the netlist lifecycle dialog.
pub fn close_netlist_lifecycle(code: &mut SourceEditingState) {
    code.source_document_dialog = false;
}

/// Draw the source document dialogs over the source editing state,
/// the netlist editor's state, the model, the workbench session and the
/// platform's state: an open file form, else Include folders. What a choice still needs of the whole
/// application is returned for the shell to carry out.
pub(in crate::workbench) fn render_source_document_dialog(
    code: &mut SourceEditingState,
    netlist: &mut NetlistDocumentState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    platform: &PlatformState,
    ctx: &Context,
) -> Option<SourceDocumentRequest> {
    if code.source_file_dialog.is_some() {
        return super::source_file_form::render(code, model, platform, wb.messages(), ctx);
    }
    if code.source_document_dialog {
        render_netlist_source_document_dialog(code, netlist, model, wb, ctx);
    }
    None
}

/// Commit the New file form, its failure said on the form, or in a failure
/// notice when the form is gone.
pub fn commit_new_file(parts: &mut SourceEditingParts<'_>) {
    let Err(error) = source_editing::commit_source_file_dialog(parts).map(|_| ()) else {
        return;
    };
    let stated = parts
        .code
        .source_file_dialog
        .as_mut()
        .map(|draft| draft.error = Some(error.clone()));
    if stated.is_none() {
        let title = parts
            .wb
            .messages()
            .text(MessageId::VerilogAFileNotChangedTitle);
        parts.model.report_failure(title, error);
    }
}

fn render_netlist_source_document_dialog(
    code: &mut SourceEditingState,
    netlist: &NetlistDocumentState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    ctx: &Context,
) {
    let messages = wb.messages();
    if generated_deck_refusal(model, netlist).is_some() {
        close_netlist_lifecycle(code);
        return;
    }
    let dialog = Dialog::new(
        messages.text(MessageId::NetlistIncludeSearchPaths),
        messages.text(MessageId::CommonClose),
    )
    .description(messages.text(MessageId::NetlistIncludeFoldersDescription))
    .size(DialogSize::SimulationWorkflow)
    .flush_body()
    // The rows fit at every desktop size; a bar would only reserve a
    // gutter that left the right edge wider than the left.
    .overlay_scrollbar()
    .primary_on_enter(false)
    .initial_focus(DialogInitialFocus::BodyControl);
    // Why the include folders last refused to change, beside them, the
    // folders kept as they were typed, until a change is kept or the dialog
    // closes.
    let refusal_id = egui::Id::new("code.source_document.include_folders_refusal");
    let read_only = model.safe_mode.project_read_only();
    let dialog = match ctx.data(|data| data.get_temp::<String>(refusal_id)) {
        // Why every row is grey is a fact about the project, not an error.
        _ if read_only => dialog.hint(messages.text(MessageId::SourceProjectReadOnly)),
        Some(refusal) => dialog
            .hint(refusal)
            .hint_tone(crate::ui::widgets::DialogHintTone::Error),
        None => dialog,
    };

    let mut search_paths = None;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        ui.add_enabled_ui(!read_only, |ui| {
            search_paths = include_folders_body(ui, code, model, messages);
        });
        None
    });
    if let Some(paths) = search_paths {
        // A folder the field added goes back into it when the chain refuses
        // it, so what was typed is not lost.
        let added = (paths.len() > model.workspace.content.project.include_search_paths().len())
            .then(|| paths.last().cloned())
            .flatten();
        // The one step of Undo, and the one refusal, a change of the same
        // setting has on the Project page.
        let mut properties = model.workspace.content.project.properties();
        properties.include_search_paths = paths;
        if let Err(error) =
            model.publish_project_properties(properties, Model::INCLUDE_FOLDERS_STEP)
        {
            if let Some(added) = added
                && code.include_search_draft.is_empty()
            {
                code.include_search_draft = added.display().to_string();
            }
            ctx.data_mut(|data| data.insert_temp(refusal_id, error));
        } else {
            ctx.data_mut(|data| data.remove::<String>(refusal_id));
        }
    }
    if matches!(
        choice,
        DialogChoice::Primary | DialogChoice::Ghost | DialogChoice::Cancelled
    ) {
        ctx.data_mut(|data| data.remove::<String>(refusal_id));
        close_netlist_lifecycle(code);
    }
}

/// The sections of a source dialog, stacked down its flush body.
pub(super) fn sections<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui)
    })
    .inner
}

/// `body` on the panel rhythm with every row on the left edge of the
/// dialog's title and footer.
pub(super) fn dialog_inset(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    // The panel body insets its rows by its own inset; this frame makes up
    // the difference to the dialog's.
    let edge = (DIALOG_BODY_INSET - PANEL_INSET) as i8;
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(edge, 0))
        .show(ui, |ui| {
            panel_body(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                body(ui);
            });
        });
}

/// The include search chain; the chain as its rows now read it, when one
/// of them changed it.
fn include_folders_body(
    ui: &mut Ui,
    code: &mut SourceEditingState,
    model: &Model,
    messages: MessageCatalog,
) -> Option<Vec<std::path::PathBuf>> {
    // The dialog's body scrolls when the rows outgrow it; a scroll area of
    // its own here only withheld a gutter on the right.
    sections(ui, |ui| include_search_paths(ui, code, model, messages))
}

/// What a press on an include folder's row asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderAction {
    Select,
    MoveUp,
    MoveDown,
    Remove,
}

/// The project's ordered include search chain.
///
/// Order is the whole setting: the resolver walks it front to back, so which
/// of two files of the same relative name a deck gets is decided here. Every
/// row states whether its directory is present, in place, because a chain
/// entry that silently does not exist is the failure this list exists to make
/// visible. The directories are looked for off the window's thread.
fn include_search_paths(
    ui: &mut Ui,
    code: &mut SourceEditingState,
    model: &Model,
    messages: MessageCatalog,
) -> Option<Vec<std::path::PathBuf>> {
    let chain = rspice_simulation::netlist_preparation::IncludeSearchChain::resolve(
        model.workspace.content.project.include_search_paths(),
        model.workspace.content.project.data_root(),
    );
    let authored = model
        .workspace
        .content
        .project
        .include_search_paths()
        .to_vec();
    let unsaved = model.workspace.content.project.data_root().is_none();
    let selected = code
        .include_search_selected
        .filter(|index| *index < authored.len());
    let mut action = None;
    let placed = chain
        .entries()
        .iter()
        .filter(|entry| entry.is_placed())
        .map(|entry| entry.resolved().to_path_buf())
        .collect::<Vec<_>>();
    let mut presence = folder_presence(
        ui.ctx(),
        egui::Id::new("netlist.include-folders.presence"),
        &placed,
    )
    .into_iter();
    // The rows run edge to edge; their words keep the dialog's inset.
    for (index, entry) in chain.entries().iter().enumerate() {
        let presence = entry.is_placed().then(|| presence.next()).flatten();
        let Some(pressed) = include_folder_row(
            ui,
            index,
            authored.len(),
            (entry, presence.unwrap_or(FolderPresence::NotFound)),
            selected == Some(index),
            messages,
        ) else {
            continue;
        };
        let mut next = authored.clone();
        match pressed {
            FolderAction::Select => code.include_search_selected = Some(index),
            FolderAction::MoveUp => {
                next.swap(index - 1, index);
                code.include_search_selected = Some(index - 1);
                action = Some(next);
            }
            FolderAction::MoveDown => {
                next.swap(index, index + 1);
                code.include_search_selected = Some(index + 1);
                action = Some(next);
            }
            FolderAction::Remove => {
                next.remove(index);
                code.include_search_selected = None;
                action = Some(next);
            }
        }
    }
    dialog_inset(ui, |ui| {
        // The rows are only part of the search: the resolver looks beside
        // the deck first and goes on past them, into the library folders
        // set in Preferences and then lib/ and models/. A list that ended at
        // its last row would misstate where a name is found.
        let library_folders = !model.library_folders().is_empty();
        let whole_search = match (authored.is_empty(), library_folders) {
            (true, false) => MessageId::NetlistIncludeSearchPathEmpty,
            (true, true) => MessageId::NetlistIncludeSearchPathEmptyWithLibraryFolders,
            (false, false) => MessageId::NetlistIncludeSearchPathThen,
            (false, true) => MessageId::NetlistIncludeSearchPathThenWithLibraryFolders,
        };
        muted_inspector_copy(ui, &messages.text(whole_search));
        if unsaved && !authored.is_empty() {
            muted_inspector_copy(
                ui,
                &messages.text(MessageId::NetlistIncludeSearchPathUnsaved),
            );
        }
        section_block_gap(ui);
        let project_folder = model.workspace.content.project.data_root();
        if let Some(folder) = include_folder_field(ui, code, project_folder, messages) {
            let mut next = authored.clone();
            next.push(folder);
            action = Some(next);
        }
    });
    action
}

/// One folder of the chain, flush to the dialog's edges: its place and its
/// path, whether it is missing or still looked for, and, while the row is hovered or selected,
/// the three things that act on it alone.
fn include_folder_row(
    ui: &mut Ui,
    index: usize,
    count: usize,
    (entry, presence): (
        &rspice_simulation::netlist_preparation::IncludeSearchEntry,
        FolderPresence,
    ),
    selected: bool,
    messages: MessageCatalog,
) -> Option<FolderAction> {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let height = property_row_height(ui);
    let shown = format!("{}. {}", index + 1, entry.authored().display());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    // The row is a painted galley, so nothing here reaches a screen reader
    // on its own, and a clickable sense makes it a tab stop that would
    // otherwise take focus silently and invisibly.
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            &shown,
        )
    });
    let mut pressed = response.clicked().then_some(FolderAction::Select);
    let acting = selected || ui.rect_contains_pointer(rect);
    // The row's actions, right to left from the inset; laid out only while
    // they show, so a resting list is its paths and nothing else.
    let mut right = rect.right() - DIALOG_BODY_INSET;
    if acting {
        let side = (height - 4.0).max(1.0);
        let actions = [
            (
                Icon::Trash,
                MessageId::NetlistIncludeSearchPathRemove,
                true,
                FolderAction::Remove,
            ),
            (
                Icon::ChevronDown,
                MessageId::NetlistIncludeSearchPathMoveDown,
                index + 1 < count,
                FolderAction::MoveDown,
            ),
            (
                Icon::ChevronUp,
                MessageId::NetlistIncludeSearchPathMoveUp,
                index > 0,
                FolderAction::MoveUp,
            ),
        ];
        for (icon, label, enabled, action) in actions {
            let slot = egui::Rect::from_center_size(
                egui::pos2(right - side * 0.5, rect.center().y),
                egui::Vec2::splat(side),
            );
            right -= side + 2.0;
            let label = messages.text(label);
            // A child of its own, so the row below starts where this one
            // ends rather than where its last action does.
            let mut slot_ui = ui.new_child(egui::UiBuilder::new().max_rect(slot));
            let button = IconButton::new(icon)
                .side(side)
                .enabled(enabled)
                .tooltip(&label)
                .show(&mut slot_ui);
            if button.clicked() {
                pressed = Some(action);
            }
        }
        right -= CONTROL_GAP - 2.0;
    }
    if ui.is_rect_visible(rect) {
        if selected {
            ui.painter().rect_filled(rect, 0.0, t.color.accent_dim);
        }
        // A path that resolves is every path's normal state, so only one
        // that does not is marked and named.
        let state = match presence {
            _ if !rspice_simulation::netlist_preparation::IncludeSearchChain::states_presence() => {
                None
            }
            FolderPresence::Found => None,
            FolderPresence::Checking => Some(MessageId::NetlistIncludeSearchPathChecking),
            FolderPresence::NotFound => Some(MessageId::NetlistIncludeSearchPathMissing),
        };
        if let Some(state) = state {
            let state = ui.painter().text(
                egui::pos2(right, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                messages.text(state),
                font.clone(),
                t.color.text_dim,
            );
            right = state.left();
            if presence == FolderPresence::NotFound {
                right -= PROBLEM_MARK_ADVANCE;
                paint_problem_mark(
                    ui.painter(),
                    egui::Rect::from_min_size(
                        egui::pos2(right, rect.center().y - PROBLEM_MARK_SIDE * 0.5),
                        egui::Vec2::splat(PROBLEM_MARK_SIDE),
                    ),
                    Problem::Warning,
                );
            }
            right -= CONTROL_GAP;
        }
        let left = rect.left() + DIALOG_BODY_INSET;
        ui.painter()
            .with_clip_rect(egui::Rect::from_x_y_ranges(
                left..=right.max(left),
                rect.y_range(),
            ))
            .text(
                egui::pos2(left, rect.center().y),
                egui::Align2::LEFT_CENTER,
                &shown,
                font,
                t.color.text,
            );
    }
    theme::paint_focus_ring(ui, &response, rect);
    response.on_hover_text(crate::workbench::documents::deck_files::path_text(
        entry.resolved(),
    ));
    pressed
}

/// The add row under the chain: the path field across the row, then
/// Browse… and Add at the field's height. Returns the folder it adds.
fn include_folder_field(
    ui: &mut Ui,
    code: &mut SourceEditingState,
    #[cfg_attr(target_arch = "wasm32", expect(unused_variables))] project_folder: Option<
        &std::path::Path,
    >,
    messages: MessageCatalog,
) -> Option<std::path::PathBuf> {
    let height = control_height(ui);
    let add_label = messages.text(MessageId::NetlistIncludeSearchPathAdd);
    let add_named = messages.text(MessageId::NetlistIncludeSearchPathAddNamed);
    let field_name = messages.text(MessageId::NetlistIncludeSearchPathField);
    let typed = !code.include_search_draft.trim().is_empty();
    let add = Button::new(&add_label)
        .accessible_label(&add_named)
        .enabled(typed);
    #[cfg(not(target_arch = "wasm32"))]
    let browse_label = messages.text(MessageId::NetlistIncludeSearchPathBrowse);
    #[cfg(not(target_arch = "wasm32"))]
    let browse = Button::new(&browse_label);
    #[cfg(not(target_arch = "wasm32"))]
    let buttons = browse.measured_width(ui) + add.measured_width(ui) + 2.0 * CONTROL_GAP;
    #[cfg(target_arch = "wasm32")]
    let buttons = add.measured_width(ui) + CONTROL_GAP;
    let mut added = None;
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = CONTROL_GAP;
            let field = ui.add_sized(
                egui::vec2((ui.available_width() - buttons).max(1.0), height),
                egui::TextEdit::singleline(&mut code.include_search_draft)
                    .font(theme::field_mono())
                    .hint_text(messages.text(MessageId::NetlistIncludeSearchPathHint))
                    .vertical_align(egui::Align::Center)
                    .margin(egui::Margin::symmetric(8, 4)),
            );
            name_control(ui, &field, &field_name);
            let entered = typed
                && field.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            #[cfg(not(target_arch = "wasm32"))]
            if browse.show(ui).clicked()
                && let Some(picked) = crate::io::native_window::FileDialog::new()
                    .set_title(messages.text(MessageId::NetlistIncludeSearchPaths))
                    .pick_folder()
            {
                added = Some(crate::state::workspace::stored_include_path(
                    &picked,
                    project_folder,
                ));
            }
            if add.show(ui).clicked() || entered {
                added = Some(std::path::PathBuf::from(code.include_search_draft.trim()));
                code.include_search_draft.clear();
            }
        },
    );
    added
}

#[cfg(test)]
mod tests;
