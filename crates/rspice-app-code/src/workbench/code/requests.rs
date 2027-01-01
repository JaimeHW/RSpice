//! What the source feature carries out for the requests its commands, dialogs,
//! navigators and pages raise, each in its own context, and what it hands
//! the shell because it reaches past that context: the file workflow, the
//! LTspice and QSPICE import, a Design document, or a transaction over the
//! whole project.
//!
//! The shell lends the context at the drain point that answered each
//! request before, so nothing runs earlier or later than it did.

use crate::workbench::MessageId;
use crate::workbench::app::dialogs::source_document;
use crate::workbench::code::SourceFeature;
use crate::workbench::code::commands::{
    CodeHandOff, NetlistEditorRequest, SourceCommand, SourceDocumentRequest, SourceRequest,
};
use crate::workbench::documents::{netlist_document, source_editing};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::StandardCommand;
use crate::workbench::state::Workspace;

/// Carry out what the source feature raised, in its context `cx`: export the
/// deck from outside the netlist page, open
/// the generated deck, open the source editor's find, validation and
/// document tools, language navigation from the caret, the Verilog-A
/// compile and its build settings, and what the feature's dialogs,
/// navigators and pages committed. What reaches past the context comes back,
/// for the shell to carry out.
pub fn answer(cx: &mut Cx<'_, SourceFeature>, request: SourceRequest) -> Option<CodeHandOff> {
    match request {
        SourceRequest::OpenNetlist => return Some(CodeHandOff::OpenNetlist),
        SourceRequest::NewDeck => return Some(CodeHandOff::NewDeck),
        SourceRequest::SaveDeckAs => return Some(CodeHandOff::SaveDeckAs),
        SourceRequest::SaveNetlistAsDeck => return Some(CodeHandOff::SaveNetlistAsDeck),
        SourceRequest::ExportDeck => return Some(CodeHandOff::ExportDeck),
        SourceRequest::ExportDeckFiles => return Some(CodeHandOff::ExportDeckFiles),
        SourceRequest::ImportVerilogA => return Some(CodeHandOff::ImportVerilogA),
        SourceRequest::ImportLtspiceSchematic => return Some(CodeHandOff::ImportLtspiceSchematic),
        SourceRequest::ImportQspiceSchematic => return Some(CodeHandOff::ImportQspiceSchematic),
        SourceRequest::ImportKicadSchematic => return Some(CodeHandOff::ImportKicadSchematic),
        SourceRequest::ExportNetlist => {
            crate::workbench::menu_bar::netlist_actions::action_export_netlist_with_io(
                cx.model,
                cx.wb,
                &mut cx.state.export_checks,
                cx.handles.export_io,
            );
        }
        SourceRequest::GenerateNetlist => {
            crate::workbench::surfaces::netlist::generation::show_generated_netlist(cx);
        }
        SourceRequest::ShowInNetlist => {
            // The instance is located in the netlist of the design as it
            // stands, so it is generated first.
            crate::workbench::surfaces::netlist::generation::refresh_generated_artifact(cx);
            return Some(CodeHandOff::ShowInNetlist);
        }
        SourceRequest::ManageSourceDocument => {
            if let Err(error) = source_document::open_source_document_dialog_in(
                cx.wb.workspace,
                cx.model,
                &mut cx.state.source_editing,
                &cx.state.netlist,
                cx.platform, cx.wb.messages(),
            ) {
                cx.wb.prompt_warning(error);
            }
        }
        SourceRequest::GoToDefinition => navigate_active_source(cx, SourceCommand::GoToDefinition),
        SourceRequest::FindReferences => navigate_active_source(cx, SourceCommand::FindReferences),
        SourceRequest::RenameSymbol => navigate_active_source(cx, SourceCommand::RenameSymbol),
        SourceRequest::CompileVerilogA => {
            // The command compiles the active Verilog-A cell view and
            // takes the reader to where its result is shown: the view is
            // edited in Design, so that is where a compile of it lands,
            // whichever workspace offered the command.
            cx.wb.activate(Workspace::Design);
            // The closure is taken now, at the click; the frame loop
            // starts the compile on its next pass. Nothing is asked.
            if let Err(error) =
                source_editing::request_veriloga_compile(&mut SourceFeature::workspace_parts(cx))
            {
                cx.wb.prompt_warning(error);
            }
        }
        SourceRequest::VerilogABuildSettings => {
            cx.wb.activate(Workspace::Design);
            if let Err(error) =
                crate::workbench::app::dialogs::veriloga_build_settings::open_veriloga_build_settings(
                    cx.model,
                    &mut cx.state.veriloga_build_settings,
                )
            {
                cx.wb.prompt_warning(error);
            }
        }
        SourceRequest::VerilogAOpenSymbol => return Some(CodeHandOff::VerilogAOpenSymbol),
        SourceRequest::CreateVerilogADevice => return Some(CodeHandOff::CreateVerilogADevice),
        SourceRequest::ImportVerilogACells => return Some(CodeHandOff::ImportVerilogACells),
        SourceRequest::SaveVerilogABuildSettings { compile } => {
            match crate::workbench::app::dialogs::veriloga_build_settings::save_veriloga_build_settings(
                cx.model,
                &mut cx.state.source_editing,
                &mut cx.state.veriloga_build_settings,
                cx.wb.messages(),
            ) {
                Ok(_) if compile => {
                    if let Err(error) = source_editing::request_veriloga_compile(
                        &mut SourceFeature::workspace_parts(cx),
                    ) {
                        let title = cx.wb.messages().text(MessageId::VerilogACompileNotStartedTitle);
                        cx.model.report_failure(title, error);
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(draft) = cx.state.veriloga_build_settings.as_mut() {
                        draft.error = Some(error);
                    }
                }
            }
        }
        SourceRequest::SourceDocument(request) => answer_source_document(cx, request),
        SourceRequest::CommitSymbolRename => {
            if let Err(error) =
                source_editing::commit_language_rename(&mut SourceFeature::workspace_parts(cx))
                && let Some(open) = cx.state.source_editing.language_tools.as_mut()
            {
                open.error = Some(error);
            }
        }
        SourceRequest::UseLibSection {
            dependency,
            original,
            replacement,
            selected,
        } => {
            use crate::workbench::documents::netlist_document::{
                OwnedNetlistReplacement, replace_deck_files_as, show_edited_includes,
            };
            let edit = match dependency.as_deref() {
                Some(identity) => {
                    OwnedNetlistReplacement::dependency(identity, &original, replacement, 1)
                }
                None => OwnedNetlistReplacement::root(&original, replacement, 1),
            };
            let messages = cx.wb.messages();
            match replace_deck_files_as(
                cx.model,
                &mut cx.state.netlist,
                vec![edit],
                messages.text(MessageId::NetlistSectionStep),
                messages,
            ) {
                Ok(_) => {
                    show_edited_includes(&cx.state.netlist, &mut cx.state.netlist_open_documents);
                    cx.wb.prompt(selected);
                }
                Err(error) => {
                    let title = cx.wb.messages().text(MessageId::NetlistSectionNotChangedTitle);
                    cx.model.report_failure(title, error);
                }
            }
        }
        SourceRequest::NewSourceFile { bundle_id, path } => {
            // The transaction's own form opens.
            let opened = source_editing::open_source_file_dialog_in_bundle(
                &mut SourceFeature::workspace_parts(cx),
                bundle_id,
                &path,
            );
            if let Err(error) = opened {
                cx.state.source_editing.source_file_dialog = None;
                cx.wb.prompt_warning(error);
            }
        }
        SourceRequest::OpenCellInstance(usage) => {
            return Some(CodeHandOff::OpenCellInstance(usage));
        }
        SourceRequest::ShowNetInSchematic { schematic, net } => {
            return Some(CodeHandOff::ShowNetInSchematic { schematic, net });
        }
        SourceRequest::ShowDirectiveNote {
            schematic,
            note,
            line,
        } => {
            return Some(CodeHandOff::ShowDirectiveNote {
                schematic,
                note,
                line,
            });
        }
        SourceRequest::ApplyNetlistQuickFix => {
            // Add file… asks for the file, which the shell's pickers do.
            if let Some(request) =
                netlist_document::language::preferred_add_file_request(&cx.state.netlist)
            {
                return Some(CodeHandOff::AddDeckFile(request));
            }
            let answer = netlist_document::language::apply_preferred_quick_fix(
                cx.model,
                &mut cx.state.netlist, cx.wb.messages(),
            );
            match answer {
                Ok(said) => cx.wb.prompt(said),
                Err(refusal) => cx.wb.prompt_warning(refusal),
            }
        }
        SourceRequest::FormatNetlistDocument => {
            crate::workbench::code::netlist_format::format_owned_netlist(cx);
        }
        SourceRequest::SaveDeckFile => {
            #[cfg(not(target_arch = "wasm32"))]
            if let Err(error) = cx.state.save_front_file(cx.wb.messages()) {
                let title = cx.wb.messages().text(MessageId::NetlistFileNotSavedTitle);
                cx.model.report_failure(title, error);
            }
        }
        SourceRequest::OpenDroppedDeck(dropped) => {
            return Some(CodeHandOff::OpenDroppedDeck(dropped));
        }
        SourceRequest::RunAnyway => {
            if crate::workbench::code::deck_run::run_anyway(cx) {
                return Some(CodeHandOff::RunAnyway);
            }
        }
    }
    None
}

/// Carry out what the netlist page's editor raised in its frame, as the
/// editor did in place: commit the text it showed, or take the undo or redo
/// step past its own history, saying why when the deck refuses it.
pub fn answer_netlist_editor(cx: &mut Cx<'_, SourceFeature>, request: NetlistEditorRequest) {
    match request {
        NetlistEditorRequest::Commit {
            front,
            cursor_line,
            now,
            new_step,
        } => netlist_document::commit_editor_edit(
            cx.model,
            &mut cx.state.netlist,
            cx.runs,
            &front,
            cursor_line,
            now,
            new_step,
        ),
        NetlistEditorRequest::StepHistory(step) => {
            let undo = step == StandardCommand::Undo;
            if let Err(error) = step_history(cx, undo) {
                let title = cx.wb.messages().text(if undo {
                    MessageId::NetlistEditNotUndoneTitle
                } else {
                    MessageId::NetlistEditNotRedoneTitle
                });
                cx.model.report_failure(title, error);
            }
        }
    }
}

/// Take the netlist page's own history step in the file in front: Undo's
/// where `undo`, otherwise Redo's. `Ok(None)` when that history holds no
/// step that way. The status line says what was taken and in which files,
/// and a file it changed that has no tab gets one.
pub fn step_history(cx: &mut Cx<'_, SourceFeature>, undo: bool) -> Result<Option<String>, String> {
    let taken = if undo {
        netlist_document::undo_netlist_edit(cx.model, &mut cx.state.netlist, cx.wb.messages())
    } else {
        netlist_document::redo_netlist_edit(cx.model, &mut cx.state.netlist, cx.wb.messages())
    }?;
    if let Some(said) = &taken {
        netlist_document::show_edited_includes(
            &cx.state.netlist,
            &mut cx.state.netlist_open_documents,
        );
        cx.wb.prompt(said.clone());
    }
    Ok(taken)
}

/// Stop a compile of text a history step has since replaced: its result
/// would be of text that is gone. What each module's compiles found stays
/// with it, as of the text it was found in.
pub fn void_veriloga_evidence(cx: &mut Cx<'_, SourceFeature>) {
    let veriloga = &mut cx.state.source_editing.veriloga;
    if let Some(module) = veriloga
        .compiles
        .stop_if_outdated(&cx.model.workspace.content.project_sources)
    {
        veriloga.compiles.discarded_unannounced = Some(module);
    }
    veriloga.live_check = Default::default();
}

/// The project keeps netlists in other files now: those that are open go by
/// them, and show what is in them.
pub fn follow_deck_files(cx: &mut Cx<'_, SourceFeature>) {
    let messages = cx.wb.messages();
    let notices = crate::workbench::documents::deck_files::follow_files(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.disk_looks,
        messages,
    );
    for notice in notices {
        cx.wb.prompt(notice);
    }
}

/// Carry out what the New file form handed over.
fn answer_source_document(cx: &mut Cx<'_, SourceFeature>, request: SourceDocumentRequest) {
    match request {
        SourceDocumentRequest::CommitNewFile => {
            source_document::commit_new_file(&mut SourceFeature::workspace_parts(cx));
        }
    }
}

/// Go to definition, Find references and Rename symbol from the caret of the
/// source editor on screen, saying why not when it cannot. Verilog-A
/// answers through the project source index, over the source editing
/// parts; a netlist answers through its own language service, and says why
/// not in the card at the caret, but for a deck with no index, which the
/// greyed command said already and the status line says again.
fn navigate_active_source(cx: &mut Cx<'_, SourceFeature>, command: SourceCommand) {
    if source_editing::design_hosts_veriloga(cx.wb.workspace, &cx.model.workspace) {
        if let Err(error) =
            crate::workbench::app::dialogs::source_language_tools::navigate_source_bundle(
                &mut SourceFeature::workspace_parts(cx),
                command,
            )
        {
            cx.wb.prompt_warning(error);
        }
        return;
    }
    let none = match command {
        SourceCommand::GoToDefinition => MessageId::NetlistSignatureNoIndex,
        _ => MessageId::NetlistFollowNoNames,
    };
    let no_index = crate::workbench::documents::netlist_document::language::index_refusal(
        cx.model,
        &cx.state.netlist,
        cx.wb.messages(),
        none,
    );
    if let Err(refusal) = navigate_netlist(cx, command) {
        say_caret_refusal(cx.wb, refusal, no_index.as_deref());
    }
}

/// Say why a command asked at the caret of the deck editor has no answer:
/// in the card at the caret, but for `no_index`, the deck having no index,
/// which the greyed command said already, on the status line alone.
pub(crate) fn say_caret_refusal(
    workbench: &mut crate::workbench::state::WorkbenchSession,
    refusal: String,
    no_index: Option<&str>,
) {
    if no_index == Some(refusal.as_str()) {
        workbench.prompt_warning(refusal);
    } else {
        crate::workbench::documents::netlist_document::say_at_caret(workbench, refusal);
    }
}

/// Go to definition, Find references and Rename symbol from the caret of
/// the netlist editor, through the engine's index of the deck and its
/// includes.
fn navigate_netlist(cx: &mut Cx<'_, SourceFeature>, command: SourceCommand) -> Result<(), String> {
    use crate::workbench::documents::netlist_document::language as netlist;
    use crate::workbench::documents::netlist_document::references;

    let message = match command {
        SourceCommand::GoToDefinition => Some(netlist::go_to_definition_at_cursor_in(
            cx.model,
            &mut cx.state.netlist,
            &mut cx.state.netlist_open_documents,
            cx.wb,
        )?),
        SourceCommand::FindReferences => Some(references::find_references(
            cx.model,
            &mut cx.state.netlist,
            cx.wb,
        )?),
        SourceCommand::RenameSymbol => {
            cx.state.deck_rename = Some(references::DeckRename::at_caret(
                cx.model,
                &mut cx.state.netlist,
                cx.wb.messages(),
            )?);
            None
        }
        _ => None,
    };
    if let Some(message) = message {
        cx.wb.prompt(message);
    }
    Ok(())
}
