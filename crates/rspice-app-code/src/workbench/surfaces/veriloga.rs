//! The Verilog-A source editor.
//!
//! A Verilog-A module is a view of a cell, so its editor is a Design-workspace
//! document: the shell draws it on the Design stage, editor only, while the
//! inspector dock states the module's facts. It edits the bundle
//! `ProjectWorkspace::active_source_owner` names, which is the bundle every
//! command, dock and dialog resolves too.

use egui::{Align, Layout, Sense, Stroke, Ui, Vec2};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::Button;
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::code::SourceFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::text_editor::text_editor_commands::ActiveSourceEditor;
use crate::workbench::{MessageId, WorkbenchSession};

use super::super::design_system::{PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, paint_problem_mark};

use crate::state::CellViewRef;
use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::workbench::app::actions::veriloga_placement::{
    VerilogAPlaceRefusal, front_veriloga_device, veriloga_placement_binding,
    veriloga_placement_target,
};
use crate::workbench::app::actions::veriloga_symbol::update_active_veriloga_symbol_in;
use crate::workbench::code::commands::{DroppedFile, SourceRequest, VerilogAStripRequest};
use crate::workbench::documents::source_editing::{
    EditorFindings, SourceEditingState, SourceEditorLanguage, show_veriloga_document_versioned,
};

#[cfg(not(target_arch = "wasm32"))]
use super::netlist::deck_bands::DiskAnswer;

const EDITOR_TOOLBAR_HEIGHT: f32 = 33.0;
const EDITOR_SCROLLBAR_INSET: f32 = 14.0;

/// Before the page draws, in the source feature's context: put the page's
/// editor in front, before the shell takes the dispatcher's answers the
/// page's context holds, so they are the answers the editor gets. The page
/// publishes it again as it draws it.
pub fn prepare(cx: &mut Cx<'_, SourceFeature>) {
    use crate::workbench::documents::source_editing::{
        active_veriloga_file_path, selected_veriloga_source_in, viewed_veriloga_header,
    };

    let Ok(selected) = selected_veriloga_source_in(cx.model) else {
        return;
    };
    let active_path = active_veriloga_file_path(&cx.state.source_editing, &selected);
    let header = viewed_veriloga_header(
        &cx.state.source_editing.veriloga,
        selected.bundle().id(),
        &active_path,
    );
    let shown_path =
        header.map_or_else(|| active_path.clone(), |(identity, _)| identity.to_owned());
    let editor = page_editor(
        cx.model,
        &cx.state.source_editing,
        cx.platform,
        &selected,
        &shown_path,
        editor_language(&selected, &active_path, header.is_some()),
        header.is_none(),
    );
    cx.wb.active_source_editor = Some(
        crate::workbench::text_editor::text_editor_commands::with_held_history_steps(
            cx.wb.active_source_editor,
            editor,
        ),
    );
}

/// Whether the page's editor's right-click menu is open, or may open on
/// what this frame carries, read from the editor the page put in front.
/// The page's context holds the menu's answers only then, so this is read
/// before the context is lent.
pub fn source_menu_open(ctx: &egui::Context, wb: &WorkbenchSession) -> bool {
    wb.active_source_editor.is_some_and(|editor| {
        crate::workbench::text_editor::virtual_text_editor::context_menu_may_show(ctx, editor.id)
    })
}

/// The language the editor reads the file it shows in: the build profile
/// beside the module is TOML; its sources, and a built-in header read in
/// place of one, are Verilog-A.
fn editor_language(
    selected: &crate::workbench::documents::source_editing::SelectedVerilogASource,
    active_path: &str,
    header_shown: bool,
) -> SourceEditorLanguage {
    if !header_shown && selected.bundle().is_build_profile(active_path) {
        SourceEditorLanguage::Toml
    } else {
        SourceEditorLanguage::VerilogA
    }
}

/// The page's editor of `shown_path`, as the Edit menu and the source menu
/// act on it. `editable` is false for a built-in header.
fn page_editor(
    model: &Model,
    code: &SourceEditingState,
    platform: &PlatformState,
    selected: &crate::workbench::documents::source_editing::SelectedVerilogASource,
    shown_path: &str,
    editor_language: SourceEditorLanguage,
    editable: bool,
) -> ActiveSourceEditor {
    let bundle_id = selected.bundle().id();
    ActiveSourceEditor {
        id: crate::workbench::documents::source_editing::source_editor_id(bundle_id, shown_path),
        // A built-in header is read here whatever the bundle allows.
        editable: editable
            && crate::workbench::documents::source_editing::source_bundle_document_is_editable_in(
                model, code, platform, bundle_id, shown_path,
            ),
        // The build profile beside the module is TOML, which the language
        // service does not index, and a built-in header is not part of the
        // bundle it indexes.
        navigable: editable && editor_language == SourceEditorLanguage::VerilogA,
        block_comments: editor_language == SourceEditorLanguage::VerilogA,
        // A step the editor's own history has not is the bundle's: a
        // format, rename or replace across its files.
        can_undo: code.source_edit_history.has_step(
            bundle_id,
            crate::workbench::framework::requests::StandardCommand::Undo,
        ),
        can_redo: code.source_edit_history.has_step(
            bundle_id,
            crate::workbench::framework::requests::StandardCommand::Redo,
        ),
        has_selection: false,
    }
}

/// Draw a Verilog-A cell view in the source feature's context, and carry out
/// what the reader pressed on the interface strip once it has drawn.
pub fn show(ui: &mut Ui, cx: &mut Cx<'_, SourceFeature>) {
    // Import and compile results are consumed by the frame loop, so a result
    // that lands while the editor is off screen is still published. Only what
    // needs this surface's pointer and context stays here.
    let t = Tokens::get(ui.ctx());
    let selected =
        crate::workbench::documents::source_editing::selected_veriloga_source_in(cx.model);
    let mut pressed = None;
    egui::Frame::new().fill(t.color.bg_app).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        // No heading above the editor: the tab names the module, the file row
        // names its source, and the toolbar holds Compile at every width.
        let selected = match selected {
            Ok(selected) => selected,
            Err(error) => {
                missing_source(ui, cx, &error);
                return;
            }
        };
        let active_path = crate::workbench::documents::source_editing::active_veriloga_file_path(
            &cx.state.source_editing,
            &selected,
        );
        // A built-in header the navigator opened is read in this same well,
        // in place of the file, and never edited.
        let header = crate::workbench::documents::source_editing::viewed_veriloga_header(
            &cx.state.source_editing.veriloga,
            selected.bundle().id(),
            &active_path,
        );
        let editor_language = editor_language(&selected, &active_path, header.is_some());
        let (shown_path, text) = match header {
            Some((identity, text)) => (identity.to_owned(), text),
            None => (
                active_path.clone(),
                selected
                    .bundle()
                    .file_content(&active_path)
                    .unwrap_or_else(|| selected.document().content()),
            ),
        };
        // The text shown is copied once for each revision of the file, not
        // once a frame.
        let shown = (
            selected.bundle().id(),
            selected.bundle().revision().get(),
            shown_path.clone(),
        );
        let mut source = match cx.state.source_editing.veriloga.shown_text.take() {
            Some((kept, text)) if kept == shown => text,
            _ => text.to_owned(),
        };
        let diagnostics = current_diagnostics(cx, &selected);
        // The inspector dock states the module's facts, so the editor takes
        // the whole document well at every width. A second copy of them beside
        // or below it would only push the source off a phone.
        let available = ui.available_rect_before_wrap();
        let mut editor_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(available)
                .layout(Layout::top_down(Align::Min)),
        );
        let mut refused = false;
        pressed = source_editor(
            &mut editor_ui,
            cx,
            &selected,
            &shown_path,
            &mut source,
            diagnostics.as_deref(),
            editor_language,
            header.is_none(),
            &mut refused,
        );
        // The text is kept while the file stands as it was shown. After an
        // edit, the editor's or one made beside it by Format, Rename, Undo
        // or a completion, the next frame copies the file as it now is.
        let unchanged = cx
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(shown.0)
            .is_some_and(|bundle| bundle.revision().get() == shown.1);
        if !refused && unchanged {
            cx.state.source_editing.veriloga.shown_text = Some((shown, source));
        }
        ui.allocate_rect(available, Sense::hover());
    });
    match pressed {
        None => {}
        Some(InterfaceAction::UpdateSymbol) => update_symbol(cx),
        Some(InterfaceAction::Show) => show_changed_instances(cx),
        Some(InterfaceAction::ShowProblems) => cx.wb.show_problem_findings(),
        Some(InterfaceAction::UpdateInstances) => update_symbol_and_instances(cx),
        Some(InterfaceAction::CompileInstead(module)) => compile_instead(cx, &module),
        Some(InterfaceAction::BuildSettings) => {
            cx.wb.outbox.push(SourceRequest::VerilogABuildSettings)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Some(InterfaceAction::ChangedOnDisk(answer, path)) => {
            answer_disk_change(cx, answer, &path);
        }
    }
}

/// Carry out what the reader answered the band over the file at
/// `logical_path`, changed on disk while it has an edit not saved yet.
#[cfg(not(target_arch = "wasm32"))]
fn answer_disk_change(cx: &mut Cx<'_, SourceFeature>, answer: DiskAnswer, logical_path: &str) {
    use crate::workbench::documents::netlist_document::{CompareSide, compare, source_file_name};
    use crate::workbench::documents::source_editing::disk_changes;

    let messages = cx.wb.messages();
    let Some(id) = cx
        .model
        .workspace
        .active_source_bundle()
        .map(crate::state::ProjectSourceBundle::id)
    else {
        return;
    };
    let answered = match answer {
        DiskAnswer::Reload => disk_changes::reload_from_disk(
            cx.model,
            &mut cx.state.source_editing,
            id,
            logical_path,
            messages,
        )
        .map(|()| MessageId::NetlistDeckReloaded),
        DiskAnswer::KeepMine => {
            disk_changes::keep_mine(cx.model, logical_path);
            Ok(MessageId::NetlistDeckKeptMine)
        }
        DiskAnswer::Compare => {
            let path = logical_path.to_owned();
            compare(
                cx.model,
                &mut cx.state.netlist,
                cx.runs,
                CompareSide::SourceOnDisk {
                    id,
                    path: path.clone(),
                },
                CompareSide::Source { id, path },
                messages,
            )
            .map(|()| {
                cx.wb.activate(crate::workbench::state::Workspace::Netlist);
                MessageId::NetlistDeckComparedWithDisk
            })
        }
    };
    let name = source_file_name(logical_path);
    match answered {
        Ok(said) => cx.wb.prompt(messages.format(said, &[("name", &name)])),
        Err(failure) => cx.wb.prompt_error(failure),
    }
}

/// Compile {module} instead: the view compiles `module` from now on, and it
/// is compiled.
fn compile_instead(cx: &mut Cx<'_, SourceFeature>, module: &str) {
    let messages = cx.wb.messages();
    let started = crate::workbench::app::dialogs::veriloga_build_settings::choose_entry_module(
        cx.model,
        &mut cx.state.source_editing,
        module,
        messages,
    )
    .and_then(|()| {
        crate::workbench::documents::source_editing::request_veriloga_compile(
            &mut SourceFeature::workspace_parts(cx),
        )
    });
    if let Err(error) = started {
        let title = messages.text(MessageId::VerilogACompileNotStartedTitle);
        cx.model.report_failure(title, error);
    }
}

/// Update symbol: bring the open view's hand-edited symbol into step with
/// its module and say what happened, then ask design to take its author
/// to it with the pins it gained selected, ready to be placed.
pub fn update_symbol(cx: &mut Cx<'_, SourceFeature>) {
    if let Some((symbol, pins)) = update_active_veriloga_symbol_in(cx.model, cx.wb) {
        cx.wb
            .outbox
            .push(VerilogAStripRequest::OpenUpdatedSymbol { symbol, pins });
    }
}

/// "The cell's schematic defines its ports, and the module's differ: en only
/// in the module": which ports differ, on the strip itself.
fn interface_mismatch_text(
    schematic: &[crate::state::PortSpec],
    module: &[crate::state::PortSpec],
    messages: crate::workbench::MessageCatalog,
) -> String {
    let missing_from = |ports: &[crate::state::PortSpec], others: &[crate::state::PortSpec]| {
        ports
            .iter()
            .filter(|port| {
                !others
                    .iter()
                    .any(|other| other.name.eq_ignore_ascii_case(&port.name))
            })
            .map(|port| port.name.clone())
            .collect::<Vec<_>>()
    };
    let mut details = Vec::new();
    for (names, clause) in [
        (
            missing_from(module, schematic),
            MessageId::VerilogAMismatchOnlyInModule,
        ),
        (
            missing_from(schematic, module),
            MessageId::VerilogAMismatchOnlyInSchematic,
        ),
    ] {
        if !names.is_empty() {
            let names = crate::workbench::documents::source_editing::sentence_names(&names);
            details.push(messages.format(clause, &[("names", &names)]));
        }
    }
    if details.is_empty() {
        details.push(messages.text(MessageId::VerilogAMismatchOrder));
    }
    messages.format(
        MessageId::VerilogAInterfaceMismatchStrip,
        &[("details", &details.join("; "))],
    )
}

/// Show: the schematic placing the cell the open view defines, with its
/// first instance selected and centred.
fn show_changed_instances(cx: &mut Cx<'_, SourceFeature>) {
    let Ok(selected) =
        crate::workbench::documents::source_editing::selected_veriloga_source_in(cx.model)
    else {
        return;
    };
    let reference = selected.view();
    let first = cx
        .model
        .cell_instances(&reference.library, &reference.cell, None)
        .into_iter()
        .next();
    if let Some(usage) = first {
        cx.wb.outbox.push(SourceRequest::OpenCellInstance(usage));
    }
}

/// Update symbol and instances: the current compile's interface made the
/// cell's after all, the pins it dropped taken off the symbol and every
/// placed instance, their wires left attached to nothing.
fn update_symbol_and_instances(cx: &mut Cx<'_, SourceFeature>) {
    use crate::workbench::documents::source_editing::{
        VerilogAModuleKey, selected_veriloga_source_in,
    };
    let Ok(selected) = selected_veriloga_source_in(cx.model) else {
        return;
    };
    let reference = selected.view().clone();
    let key = VerilogAModuleKey::of(&selected);
    let Some(receipt) = cx.state.source_editing.veriloga.compiles.receipt_mut(&key) else {
        return;
    };
    let outcome =
        cx.model
            .publish_compiled_interface(&reference, receipt.compilation.report(), true);
    if let crate::state::VerilogAInterfaceOutcome::Refused(reason) = &outcome {
        cx.wb.prompt_warning(reason.clone());
    }
    receipt.interface = Some(outcome);
}

/// Place in <schematic>: ask design to switch to `target`, or to the
/// schematic the device in front is offered to, and arm the device there,
/// as the shelf arms a cell. Refused, with nothing asked, while there is
/// nothing to place or nowhere to place it.
pub fn place_veriloga_device(
    cx: &mut Cx<'_, SourceFeature>,
    target: Option<CellViewRef>,
) -> Result<(), VerilogAPlaceRefusal> {
    let veriloga = &cx.state.source_editing.veriloga;
    let device =
        front_veriloga_device(cx.model, veriloga).ok_or(VerilogAPlaceRefusal::NotACellView)?;
    let binding = veriloga_placement_binding(cx.model, veriloga, &device)?;
    let target = target
        .or_else(|| veriloga_placement_target(cx.model, &device))
        .ok_or(VerilogAPlaceRefusal::NoSchematic)?;
    cx.wb.outbox.push(VerilogAStripRequest::Place {
        target,
        binding: Box::new(binding),
    });
    Ok(())
}

/// Import the Verilog-A sources dropped on the window, wherever they were
/// dropped: one root and its includes, or several roots. Every dropped file
/// is read, and the import sorts roots from the files they include. What
/// could not be read is said in the window's failure dialog.
pub fn import_dropped_veriloga_files(
    model: &mut crate::workbench::app_state::Model,
    veriloga: &mut crate::workbench::documents::source_editing::VerilogAWorkbenchState,
    dropped: &[DroppedFile],
    messages: crate::workbench::MessageCatalog,
) {
    let result = dropped
        .iter()
        .map(dropped_source)
        .collect::<Result<Vec<_>, _>>()
        .and_then(|sources| {
            crate::workbench::documents::source_editing::import_dropped_veriloga_sources(
                model, veriloga, sources,
            )
        });
    if let Err(error) = result {
        let title = messages.text(MessageId::VerilogANotImportedTitle);
        model.report_failure(title, error);
    }
}

/// One dropped file's name, text and folder.
fn dropped_source(
    file: &DroppedFile,
) -> Result<crate::workbench::documents::source_editing::PickedSource, String> {
    let name = (!file.name.trim().is_empty())
        .then(|| file.name.clone())
        .or_else(|| {
            file.path
                .as_deref()
                .and_then(std::path::Path::file_name)
                .and_then(std::ffi::OsStr::to_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| "A dropped file has no name.".to_owned())?;
    let bytes = if let Some(bytes) = file.bytes.as_ref() {
        Ok(bytes.to_vec())
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        {
            file.path
                .as_deref()
                .ok_or_else(|| format!("{name} has neither bytes nor a native path."))
                .and_then(|path| std::fs::read(path).map_err(|error| format!("{name}: {error}")))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(format!(
                "The browser did not provide the contents of {name}."
            ))
        }
    }?;
    // The browser keeps a source in memory, so it holds each to a size.
    if cfg!(target_arch = "wasm32") && bytes.len() > crate::state::MAX_PROJECT_CODE_SOURCE_BYTES {
        return Err(format!(
            "{name} exceeds the supported {}-byte limit.",
            crate::state::MAX_PROJECT_CODE_SOURCE_BYTES
        ));
    }
    let contents =
        String::from_utf8(bytes).map_err(|error| format!("{name} is not valid UTF-8: {error}"))?;
    Ok(crate::workbench::documents::source_editing::PickedSource {
        folder: file
            .path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf),
        name,
        contents,
    })
}

/// The editor and the rows above it, and what the reader pressed on the
/// interface strip.
fn source_editor(
    ui: &mut Ui,
    cx: &mut Cx<'_, SourceFeature>,
    selected: &crate::workbench::documents::source_editing::SelectedVerilogASource,
    active_path: &str,
    source: &mut String,
    // `None` when the source changed after its last check.
    diagnostics: Option<&SourceDiagnosticCollection>,
    editor_language: SourceEditorLanguage,
    // False for a built-in header: it is read here, and nothing that writes
    // a file, searches the bundle, or records a place in it applies.
    editable: bool,
    // Set when the file refused an edit made in the editor.
    refused: &mut bool,
) -> Option<InterfaceAction> {
    let t = Tokens::get(ui.ctx());
    let editor_id = egui::Id::new((
        "workbench.veriloga.source",
        selected.bundle().id(),
        active_path,
    ));
    // What the editor's reading says of the file shown, for the assist and
    // the highlighter; a built-in header has none.
    let reading = editable
        .then(|| {
            crate::workbench::documents::source_editing::file_reading_for(
                &mut cx.state.source_editing.veriloga,
                selected.bundle(),
                active_path,
                source,
            )
        })
        .flatten();
    let (toolbar, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), EDITOR_TOOLBAR_HEIGHT),
        Sense::hover(),
    );
    // The page's tone, which the active document tab above wears too: the
    // tab opens onto this row.
    ui.painter().rect_filled(toolbar, 0.0, t.color.bg_app);
    ui.painter().hline(
        toolbar.x_range(),
        toolbar.bottom(),
        Stroke::new(1.0, t.color.border),
    );
    let path_clip = egui::Rect::from_min_max(
        egui::pos2(toolbar.left() + 8.0, toolbar.top()),
        egui::pos2(toolbar.right() - 8.0, toolbar.bottom()),
    );
    let messages = cx.wb.messages();
    let toolbar_content_right = toolbar.right() - EDITOR_SCROLLBAR_INSET;
    if cx.state.source_editing.veriloga.compiles.busy() {
        // The strip counts the seconds of a running compile.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }
    // Neutral text, and a mark only where the reader has to act. A clean
    // compile leaves the corner empty and gives the whole row to the path.
    // A built-in header is no part of the compile: the corner says it is
    // read only.
    let status = if editable {
        crate::workbench::documents::source_editing::veriloga_compile_status(
            &cx.state.source_editing.veriloga,
            selected,
            messages,
        )
    } else {
        Some((messages.text(MessageId::SourceHeaderReadOnlyStatus), None))
    };
    let status_left = status.map_or(toolbar_content_right, |(status, problem)| {
        let galley = ui.painter().layout_no_wrap(
            status.clone(),
            theme::mono(tokens::FS_0, FontWeight::Medium),
            t.color.text_dim,
        );
        let mut left = toolbar_content_right - galley.size().x - 8.0;
        let status_rect = egui::Rect::from_min_size(
            egui::pos2(left, toolbar.center().y - galley.size().y * 0.5),
            galley.size(),
        );
        ui.painter()
            .galley(status_rect.min, galley, t.color.text_dim);
        // A screen reader can read the strip as a status, but it is not a live
        // region: the status bar already announces the compile result once.
        let status_response = ui.interact(
            status_rect,
            editor_id.with("compile-status"),
            Sense::hover(),
        );
        ui.ctx().accesskit_node_builder(status_response.id, |node| {
            node.set_role(egui::accesskit::Role::Status);
            node.set_label(status);
        });
        if let Some(problem) = problem {
            left -= PROBLEM_MARK_GAP;
            paint_problem_mark(
                ui.painter(),
                egui::Rect::from_center_size(
                    egui::pos2(left - PROBLEM_MARK_SIDE / 2.0, toolbar.center().y),
                    Vec2::splat(PROBLEM_MARK_SIDE),
                ),
                problem,
            );
            left -= PROBLEM_MARK_SIDE;
        }
        left
    });
    // The path keeps out of the status, and gives way from its front, so the
    // file's name shows however long the folders before it are.
    let path_right = (status_left - 9.0).max(path_clip.left());
    let path_font = theme::mono(tokens::FS_0, FontWeight::Medium);
    let shown = selected.bundle().shown_path(active_path);
    // The source of a cell in a library kept in a folder of its own is in
    // that folder, so the folder is what says where it is.
    let view = selected.view();
    let shown = match cx.model.library_manager.reference(&view.library) {
        Some(library) if editable => format!(
            "{}/{}/{}: {shown}",
            library.path.as_str(),
            view.cell,
            view.view
        ),
        _ => shown,
    };
    let path =
        crate::ui::panels::elide_path_front(ui, &shown, &path_font, path_right - path_clip.left());
    ui.painter().text(
        egui::pos2(path_clip.left(), toolbar.center().y),
        egui::Align2::LEFT_CENTER,
        path,
        path_font,
        t.color.text_dim,
    );
    #[cfg(not(target_arch = "wasm32"))]
    let answered = (editable && selected.bundle().changed_under_edit(active_path))
        .then(|| {
            let name = crate::workbench::documents::netlist_document::source_file_name(active_path);
            super::netlist::deck_bands::changed_on_disk(ui, &name, messages)
        })
        .flatten()
        .map(|answer| InterfaceAction::ChangedOnDisk(answer, active_path.to_owned()));
    #[cfg(target_arch = "wasm32")]
    let answered = None;
    let pressed = interface_strip(ui, cx, selected).or(answered);
    let editor = page_editor(
        cx.model,
        &cx.state.source_editing,
        cx.platform,
        selected,
        active_path,
        editor_language,
        editable,
    );
    super::netlist::publish_source_editor(ui.ctx(), cx.wb, editor);
    // A source whose cell is read-only is read here as its drawings are; the
    // banner over the page says why.
    let writable = editable
        && crate::workbench::documents::source_editing::source_bundle_takes_typing(
            cx.model,
            cx.platform,
            selected.bundle(),
        );
    // What an include in this file may name: the bundle's other sources.
    let include_files = selected
        .bundle()
        .files()
        .iter()
        .map(crate::state::ProjectSourceFile::logical_path)
        .chain([selected.bundle().root().logical_path()])
        .filter(|path| {
            !crate::state::project_source_paths_equal(path, active_path)
                && !selected.bundle().is_build_profile(path)
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // A file the project no longer holds, or every file of a project
    // closed, lets go of its editor and undo history; each file the project
    // holds keeps its own.
    let mut open = cx
        .model
        .workspace
        .content
        .project_sources
        .iter_bundles()
        .flat_map(|bundle| {
            std::iter::once(bundle.root().logical_path())
                .chain(
                    bundle
                        .files()
                        .iter()
                        .map(crate::state::ProjectSourceFile::logical_path),
                )
                .map(move |path| {
                    crate::workbench::documents::source_editing::source_editor_id(bundle.id(), path)
                })
        })
        .collect::<Vec<_>>();
    // A built-in header is no file of a bundle; while it is shown it keeps
    // its caret, selection and find bar like any file.
    open.push(editor_id);
    crate::workbench::documents::source_editing::release_closed_code_editors(
        ui.ctx(),
        "workbench.veriloga.source",
        &open,
    );
    // The marks an include takes for the findings of the files it reaches,
    // and whether a step through the findings goes on to other files.
    let (included, crosses_files) = match diagnostics {
        Some(findings) => crate::workbench::documents::source_editing::elsewhere_findings_for(
            &mut cx.state.source_editing.veriloga,
            reading.as_ref(),
            active_path,
            findings,
        ),
        None => (std::sync::Arc::default(), false),
    };
    let interaction = egui::Frame::new()
        .fill(t.color.bg_inset)
        .show(ui, |ui| {
            let interaction = show_veriloga_document_versioned(
                ui,
                (
                    "workbench.veriloga.source",
                    selected.bundle().id(),
                    active_path,
                ),
                source,
                selected.bundle().revision().get(),
                editor_language,
                diagnostics.map_or(EditorFindings::Outdated, EditorFindings::Current),
                Some(active_path),
                writable,
                messages,
                crate::workbench::documents::source_editing::VerilogASourceContext {
                    include_files: &include_files,
                    reading: reading.as_deref(),
                    included: &included,
                    crosses_files,
                },
            );
            if writable && interaction.changed {
                match crate::workbench::documents::source_editing::replace_selected_veriloga_file(
                    &mut SourceFeature::workspace_parts(cx),
                    selected,
                    active_path,
                    source.clone(),
                ) {
                    Ok(true) => {}
                    Ok(false) => {}
                    Err(error) => {
                        *refused = true;
                        let title = cx.wb.messages().text(MessageId::VerilogAEditNotKeptTitle);
                        cx.model.report_failure(
                            title,
                            format!("Could not update {active_path}: {error}"),
                        );
                        // The editor goes back to the source as it is stored.
                        crate::workbench::text_editor::virtual_text_editor::resynchronize(
                            ui.ctx(),
                            crate::workbench::documents::source_editing::source_editor_id(
                                selected.bundle().id(),
                                active_path,
                            ),
                        );
                    }
                }
            }
            interaction
        })
        .inner;
    // A built-in header keeps the menu for reading: its writes are disabled
    // and its language group hidden through the editor published above. The
    // rows read the page's context, which holds the menu's answers while the
    // menu is open or opening; the row chosen runs once the page has drawn.
    let choice = crate::workbench::chrome::title_bar::source_editor_context_menu_over(
        &interaction.response,
        |ctx| {
            super::netlist::source_menu::rows(crate::workbench::code::SOURCE_EDITOR_MENU, cx, ctx)
        },
    );
    if let Some(choice) = choice {
        cx.execute(choice.command());
    }
    if interaction.refused_edit {
        let why = crate::workbench::documents::source_editing::standing_block_reason(
            cx.model,
            cx.platform,
            Some(selected.bundle()),
        )
        .filter(|_| editable)
        .unwrap_or(MessageId::SourceHeaderReadOnly);
        cx.wb.prompt_warning(messages.text(why));
    } else if let Some(announcement) = interaction.announcement.clone() {
        cx.wb.prompt(announcement);
    }
    if let (Some(step), Some(findings)) = (interaction.cross_problem, diagnostics)
        && let Some(said) =
            crate::workbench::documents::source_editing::step_to_problem_in_next_file(
                ui.ctx(),
                &cx.model.workspace,
                &mut cx.state.source_editing,
                selected.bundle(),
                active_path,
                findings,
                step,
                messages,
            )
    {
        cx.wb.prompt(said);
    }
    if !editable {
        return pressed;
    }
    // Every request below names the bundle this editor is showing, never a
    // language-wide default: Find, Format and the language tools must act on
    // the cell view in front of the reader.
    let bundle_id = selected.bundle().id();
    if let Some(search) = interaction.find_in_files.as_ref() {
        crate::workbench::documents::source_editing::list_matches_in_bundle(
            cx.wb,
            selected.bundle(),
            search,
        );
    }
    if writable && let Some(step) = interaction.unanswered_history {
        match cx.state.source_editing.source_edit_history.step_in(
            cx.model,
            bundle_id,
            step,
            cx.wb.messages(),
        ) {
            Ok(true) => crate::workbench::documents::source_editing::invalidate_veriloga_evidence(
                &mut SourceFeature::workspace_parts(cx),
                bundle_id,
            ),
            Ok(false) => {}
            Err(error) => {
                let title = cx.wb.messages().text(
                    if step == crate::workbench::framework::requests::StandardCommand::Undo {
                        MessageId::NetlistEditNotUndoneTitle
                    } else {
                        MessageId::NetlistEditNotRedoneTitle
                    },
                );
                cx.model.report_failure(title, error);
            }
        }
    }
    super::netlist::settle_source_editor(
        ui.ctx(),
        cx.wb,
        page_editor(
            cx.model,
            &cx.state.source_editing,
            cx.platform,
            selected,
            active_path,
            editor_language,
            editable,
        ),
    );
    cx.state.source_editing.source_carets.insert(
        (bundle_id, active_path.to_owned()),
        interaction.cursor_char_index,
    );
    if editor_language == SourceEditorLanguage::VerilogA {
        let project_id = cx.model.workspace.content.project.id();
        crate::workbench::documents::source_editing::drive_veriloga_live_check(
            ui.ctx(),
            &mut cx.state.source_editing.veriloga,
            project_id,
            selected,
        );
    }
    let selection_key = (bundle_id, active_path.to_owned());
    if let Some(range) = interaction.selected_char_range {
        cx.state
            .source_editing
            .source_selections
            .insert(selection_key, range);
    } else {
        cx.state
            .source_editing
            .source_selections
            .remove(&selection_key);
    }
    if crate::workbench::text_editor::text_editor_commands::take_format_document_request(
        ui, editor_id,
    ) && let Err(error) = crate::workbench::documents::source_editing::format_language_document(
        &mut SourceFeature::workspace_parts(cx),
        bundle_id,
        active_path,
    ) {
        let title = cx.wb.messages().text(MessageId::VerilogANotFormattedTitle);
        cx.model.report_failure(title, error);
    }
    pressed
}

/// The line under the toolbar that states a finding about the module the
/// view compiles: the source does not declare it, its ports differ from the
/// cell's schematic, they could not be written, or a hand-edited symbol has
/// drifted from them, with what puts it right beside it. With nothing to say
/// it takes no room at all. It says what the reader pressed.
fn interface_strip(
    ui: &mut Ui,
    cx: &Cx<'_, SourceFeature>,
    selected: &crate::workbench::documents::source_editing::SelectedVerilogASource,
) -> Option<InterfaceAction> {
    use crate::workbench::app_state::model::interface_mismatch_detail;
    use crate::workbench::documents::source_editing::{
        VerilogAInterfaceFinding, interface_change_text, interface_finding, interface_held_text,
        symbol_drift_text, veriloga_receipt,
    };

    let reference = selected.view();
    let t = Tokens::get(ui.ctx());
    let messages = cx.wb.messages();
    let veriloga = &cx.state.source_editing.veriloga;
    let receipt = veriloga_receipt(veriloga, selected);
    // What an earlier compile said of a module the text no longer has waits
    // until there is one to say it of.
    let undeclared = veriloga
        .undeclared_module
        .offered(selected)
        .zip(selected.selected_module());
    let finding = match undeclared {
        Some(_) => None,
        None => interface_finding(veriloga, receipt, reference),
    };
    let (text, tone, detail, action) = match finding {
        Some(VerilogAInterfaceFinding::SchematicMismatch { schematic, module }) => (
            interface_mismatch_text(schematic, module, messages),
            t.color.err,
            Some(interface_mismatch_detail(reference, schematic, module)),
            StripAction::ShowProblems,
        ),
        Some(VerilogAInterfaceFinding::Refused(reason)) => (
            messages.format(
                MessageId::VerilogAInterfaceRefusedStrip,
                &[("reason", reason)],
            ),
            t.color.warn,
            None,
            StripAction::None,
        ),
        Some(VerilogAInterfaceFinding::Held { removed, instances }) => (
            interface_held_text(removed, instances, messages),
            t.color.warn,
            None,
            StripAction::UpdateInstances,
        ),
        Some(VerilogAInterfaceFinding::Changed(change)) => (
            interface_change_text(change, messages),
            t.color.text_dim,
            None,
            StripAction::Show,
        ),
        Some(VerilogAInterfaceFinding::SymbolDrift(drift)) => (
            symbol_drift_text(drift, messages),
            t.color.warn,
            None,
            if drift.updatable() {
                StripAction::UpdateSymbol
            } else {
                StripAction::None
            },
        ),
        None => {
            let (offered, module) = undeclared?;
            (
                messages.format(
                    MessageId::VerilogAModuleNotDeclaredStrip,
                    &[("module", module)],
                ),
                t.color.warn,
                None,
                match offered {
                    [] => StripAction::None,
                    [_] | [_, _] => StripAction::CompileInstead(offered.to_vec()),
                    _ => StripAction::BuildSettings,
                },
            )
        }
    };
    // A read-only cell is told what is wrong, and offered nothing that would
    // write it.
    let action = match action {
        StripAction::CompileInstead(_)
        | StripAction::UpdateSymbol
        | StripAction::UpdateInstances
            if cx.model.view_read_only_cause(reference).is_some() =>
        {
            StripAction::None
        }
        action => action,
    };
    let (strip, response) = ui.allocate_exact_size(
        Vec2::new(
            ui.available_width(),
            EDITOR_TOOLBAR_HEIGHT.max(t.metrics.ctl_h),
        ),
        Sense::hover(),
    );
    // The strip shares the toolbar's fill, so the rule above it is what keeps
    // a finding from reading as a second row of tools.
    ui.painter().rect_filled(strip, 0.0, t.color.bg_app);
    for y in [strip.top() + 0.5, strip.bottom()] {
        ui.painter()
            .hline(strip.x_range(), y, Stroke::new(1.0, t.color.border));
    }
    // The toolbar's left inset, and its status text's right edge.
    let content = strip.shrink2(Vec2::new(8.0, 0.0));
    let mut actions = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_max(
                content.min,
                egui::pos2(content.right() - EDITOR_SCROLLBAR_INSET, content.bottom()),
            ))
            .layout(Layout::right_to_left(Align::Center)),
    );
    actions.spacing_mut().item_spacing.x = 6.0;
    let mut instead = None;
    let clicked = match &action {
        StripAction::None => false,
        // Laid from the right, so the first the source declares reads first.
        StripAction::CompileInstead(modules) => {
            for module in modules.iter().rev() {
                let label =
                    messages.format(MessageId::VerilogACompileInstead, &[("module", module)]);
                if Button::new(&label).show(&mut actions).clicked() {
                    instead = Some(module.clone());
                }
            }
            instead.is_some()
        }
        StripAction::BuildSettings => {
            Button::new(&messages.text(MessageId::VerilogABuildSettingsTitle))
                .show(&mut actions)
                .clicked()
        }
        StripAction::UpdateSymbol => Button::new(&messages.text(MessageId::VerilogAUpdateSymbol))
            .show(&mut actions)
            .clicked(),
        StripAction::ShowProblems => Button::new(&messages.text(MessageId::VerilogAShowInProblems))
            .show(&mut actions)
            .clicked(),
        StripAction::UpdateInstances => {
            Button::new(&messages.text(MessageId::VerilogAUpdateSymbolAndInstances))
                .show(&mut actions)
                .clicked()
        }
        StripAction::Show => Button::new(&messages.text(MessageId::VerilogAShowInstances))
            .show(&mut actions)
            .clicked(),
    };
    let text_right = actions.min_rect().left().min(content.right()) - 8.0;
    let icon = egui::Rect::from_center_size(
        egui::pos2(content.left() + 7.0, content.center().y),
        Vec2::splat(14.0),
    );
    let glyph = match action {
        StripAction::Show => crate::workbench::design_system::WorkbenchIcon::Instance,
        StripAction::None
        | StripAction::CompileInstead(_)
        | StripAction::BuildSettings
        | StripAction::UpdateSymbol
        | StripAction::ShowProblems
        | StripAction::UpdateInstances => crate::workbench::design_system::WorkbenchIcon::Warning,
    };
    glyph.paint(ui.painter(), icon, tone);
    let text_clip = egui::Rect::from_min_max(
        egui::pos2(icon.right() + 7.0, strip.top()),
        egui::pos2(text_right.max(icon.right() + 7.0), strip.bottom()),
    );
    ui.painter().with_clip_rect(text_clip).text(
        egui::pos2(text_clip.left(), strip.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        theme::sans(tokens::FS_0, FontWeight::Medium),
        tone,
    );
    if let Some(detail) = detail {
        response.on_hover_text(detail);
    }
    if !clicked {
        return None;
    }
    match action {
        StripAction::None => None,
        StripAction::CompileInstead(_) => instead.map(InterfaceAction::CompileInstead),
        StripAction::BuildSettings => Some(InterfaceAction::BuildSettings),
        StripAction::ShowProblems => Some(InterfaceAction::ShowProblems),
        StripAction::UpdateSymbol => Some(InterfaceAction::UpdateSymbol),
        StripAction::UpdateInstances => Some(InterfaceAction::UpdateInstances),
        StripAction::Show => Some(InterfaceAction::Show),
    }
}

/// What the reader pressed on the interface strip.
enum InterfaceAction {
    /// Update symbol, beside a hand-edited symbol's drift.
    UpdateSymbol,
    /// Show, beside what a compile changed in placed instances.
    Show,
    /// Show in Problems, beside ports that differ from the schematic.
    ShowProblems,
    /// Update symbol and instances, beside ports a compile held back.
    UpdateInstances,
    /// Compile this module instead, beside one the source does not declare.
    CompileInstead(String),
    /// Build settings, where the source declares many modules to compile
    /// instead.
    BuildSettings,
    /// The answer to the band over the file at the path, changed on disk
    /// while it has an edit not saved yet.
    #[cfg(not(target_arch = "wasm32"))]
    ChangedOnDisk(DiskAnswer, String),
}

/// What the interface strip offers.
enum StripAction {
    /// The strip states a finding with nothing to press.
    None,
    /// Compile one of these in place of a module the source does not declare.
    CompileInstead(Vec<String>),
    /// Choose among many in Build settings.
    BuildSettings,
    /// Bring a hand-edited symbol up to date and take its author to it.
    UpdateSymbol,
    /// Take the ports the module dropped off the symbol and the placed
    /// instances, though wires hold them.
    UpdateInstances,
    /// Take the reader to the placed instances a compile changed.
    Show,
    /// Take the reader to the finding in Problems.
    ShowProblems,
}

fn current_diagnostics(
    cx: &Cx<'_, SourceFeature>,
    selected: &crate::workbench::documents::source_editing::SelectedVerilogASource,
) -> Option<std::sync::Arc<SourceDiagnosticCollection>> {
    crate::workbench::documents::source_editing::veriloga_current_diagnostics(
        &cx.state.source_editing.veriloga,
        selected,
    )
}

/// The view has no bundle to show.
///
/// A Verilog-A cell view without its bundle is a defect of that view, and the
/// resolver's error names it exactly. Nothing here offers a remedy that is not
/// one: there is no project-wide source to fall back to.
fn missing_source(ui: &mut Ui, cx: &Cx<'_, SourceFeature>, error: &str) {
    super::super::design_system::empty_state(
        ui,
        super::super::design_system::WorkbenchIcon::VerilogA,
        &cx.wb.messages().text(MessageId::VerilogANoSource),
        error,
    );
}
