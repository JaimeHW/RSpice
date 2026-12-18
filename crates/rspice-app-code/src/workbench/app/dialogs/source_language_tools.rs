//! Rename symbol, Go to definition and Find references for Verilog-A
//! sources, from the caret of the source editor on screen.
//!
//! Go to definition moves the caret to the definition, opening its file when
//! it lives in another file of the bundle, or the built-in header, read-only,
//! when the header defines it. Find references lists every
//! occurrence in the bottom dock's References page, one row each with its
//! file, line, column and text, and states the count on the status bar.
//! Rename symbol is a command form: the name, the new name, and under it
//! how many occurrences in how many files a rename rewrites.
//!
//! These used to be views of a nine-tab "Source navigation and language
//! tools" dialog (document symbols, completion, hover, signature help,
//! definitions, declarations, references, workspace symbols, code actions)
//! that had to be opened to use any of them. The dialog is deleted; what it
//! answered that a reader acts on is here, and Format document formats from
//! the editor.
//!
//! Every answer is bound to the exact closure the index was built from. A
//! rename refuses rather than applying to a newer revision, and says so.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use egui::{Context, Id};

use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::code::commands::SourceCommand;
use crate::workbench::documents::source_editing::{self, SourceEditingParts, SourceEditingState};
use crate::workbench::{MessageCatalog, MessageId};

const NEW_NAME_FIELD: &str = "workbench.rename-symbol.new-name";

/// Go to definition, Find references and Rename symbol from the caret of the
/// source editor on screen, in the Verilog-A bundle it shows, through the
/// project source index. A netlist answers through its own language service
/// instead, which the shell asks.
pub fn navigate_source_bundle(
    parts: &mut SourceEditingParts<'_>,
    command: SourceCommand,
) -> Result<(), String> {
    let messages = parts.wb.messages();
    let no_bundle = || messages.text(MessageId::SourceNoBundle);
    let bundle_id = parts
        .model
        .workspace
        .active_source_bundle()
        .map(crate::state::ProjectSourceBundle::id)
        .ok_or_else(no_bundle)?;
    let logical_path = source_editing::active_bundle_path(&parts.model.workspace, parts.code)
        .ok_or_else(no_bundle)?;
    // The caret the editor last reported for this document.
    let caret = parts
        .code
        .source_carets
        .get(&(bundle_id, logical_path.clone()))
        .copied()
        .unwrap_or(0);
    // Built from the exact closure on screen. Rename keeps it as the form's
    // state; the other two borrow it and leave an open form as they found it.
    let previous = parts.code.language_tools.take();
    if let Err(error) =
        source_editing::open_language_tools_in_bundle(parts, bundle_id, &logical_path, caret)
    {
        parts.code.language_tools = previous;
        return Err(error);
    }
    let caret_name = parts
        .code
        .language_tools
        .as_ref()
        .map(|tools| tools.query.clone())
        .unwrap_or_default();
    if command == SourceCommand::RenameSymbol {
        if caret_name.is_empty() {
            parts.code.language_tools = previous;
            return Err(messages.text(MessageId::SourcePlaceCaretToRename));
        }
        if let Some(tools) = parts.code.language_tools.as_mut() {
            tools.replacement = caret_name;
        }
        return Ok(());
    }
    let tools = std::mem::replace(&mut parts.code.language_tools, previous)
        .ok_or_else(|| messages.text(MessageId::SourceIndexUnavailable))?;
    if command == SourceCommand::FindReferences {
        if caret_name.is_empty() {
            return Err(messages.text(MessageId::SourcePlaceCaretToFindReferences));
        }
        list_references(parts, &tools.index, &logical_path, caret, &caret_name);
        return Ok(());
    }
    if caret_name.is_empty() {
        return Err(messages.text(MessageId::SourcePlaceCaretToGoToDefinition));
    }
    let definition = tools
        .index
        .definition_at(&logical_path, caret, &caret_name)
        .ok_or_else(|| messages.format(MessageId::SourceNoDefinition, &[("name", &caret_name)]))?;
    if let Some(identity) = definition.header {
        // The header is read in place of the file in front, as the navigator
        // opens it.
        parts.code.veriloga.viewed_header = Some(source_editing::VerilogAHeaderView {
            bundle_id,
            over: logical_path,
            identity,
        });
    } else if !crate::state::project_source_paths_equal(&definition.logical_path, &logical_path) {
        parts.code.veriloga.selected_file = Some(source_editing::VerilogAFileSelection {
            bundle_id,
            logical_path: definition.logical_path.clone(),
        });
    }
    // The page hands this to the editor it draws next, which is the
    // definition's file or header.
    parts.wb.outbox.push(
        crate::workbench::framework::requests::SourceEditorRequest::RevealLine(definition.line),
    );
    Ok(())
}

/// Find references: one row per occurrence on the References page of the
/// bottom dock, the page brought forward, and the count on the status bar.
fn list_references(
    parts: &mut SourceEditingParts<'_>,
    index: &source_editing::LanguageServiceIndex,
    logical_path: &str,
    caret: usize,
    name: &str,
) {
    let references = index.references_at(logical_path, caret, name);
    let files = references
        .iter()
        .map(|reference| crate::state::project_source_path_key(&reference.logical_path))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let rows = references
        .iter()
        .map(|reference| crate::workbench::state::SourceReference {
            logical_path: reference.logical_path.clone(),
            include: None,
            line: reference.line,
            column: reference.column,
            text: reference.line_preview.clone(),
        })
        .collect::<Vec<_>>();
    let revision = parts
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(index.bundle_id)
        .map_or(0, |bundle| bundle.revision().get());
    if !rows.is_empty() {
        parts
            .wb
            .show_references(crate::workbench::state::SourceReferences::new(
                name.to_owned(),
                index.bundle_id,
                revision,
                rows,
            ));
    }
    let messages = parts.wb.messages();
    parts.wb.prompt(match references.len() {
        0 => messages.format(MessageId::SourceNoReferences, &[("name", name)]),
        count => messages.format(
            MessageId::SourceReferencesFound,
            &[
                (
                    "references",
                    &messages.counted(
                        count,
                        MessageId::CountOneReference,
                        MessageId::CountReferences,
                    ),
                ),
                ("name", name),
                (
                    "files",
                    &messages.counted(files, MessageId::CountOneFile, MessageId::CountFiles),
                ),
            ],
        ),
    });
}

/// Rename symbol: the name under the caret, the new name, and how far a
/// rename of it reaches; or why renaming to the new name, worked out once
/// for each new name, refuses. Over the source editing state, the model and
/// the platform's state. Enter renames; Esc and Cancel close. Returns
/// whether the reader asked for the rename.
pub(in crate::workbench) fn render_rename_symbol_form(
    code: &mut SourceEditingState,
    model: &Model,
    platform: &PlatformState,
    ctx: &Context,
    messages: MessageCatalog,
) -> bool {
    let Some(tools) = code.language_tools.as_ref() else {
        return false;
    };
    let (bundle_id, active_path) = (tools.index.bundle_id, tools.active_path.clone());
    let blocked =
        source_editing::source_file_mutation_block_reason_in(model, code, platform, messages)
            .or_else(|| {
                (!source_editing::source_bundle_document_is_editable_in(
                    model,
                    code,
                    platform,
                    bundle_id,
                    &active_path,
                ))
                .then(|| {
                    messages.format(MessageId::SourceRenameReadOnly, &[("file", &active_path)])
                })
            });
    let Some(tools) = code.language_tools.as_mut() else {
        return false;
    };
    // Taken before the plan, which holds the form's state while it is read.
    let query = tools.query.clone();
    let mut replacement = tools.replacement.clone();
    let current = model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .is_some_and(|bundle| tools.reads(model.workspace.content.project.id(), bundle));
    let unchanged = tools.unchanged();
    // How far a rename reaches, typed or not: the uses of the name under the
    // caret it would rewrite.
    let reach = Some(
        tools
            .index
            .rename_extent_at(&active_path, tools.caret, &query),
    )
    .filter(|(places, _)| *places > 0)
    .map(|(places, files)| {
        messages.format(
            MessageId::SourceRenameReach,
            &[(
                "extent",
                &source_editing::extent_words(messages, places, files),
            )],
        )
    });
    let refusal = if let Some(error) = tools.error.clone() {
        Some(error)
    } else if !current {
        Some(messages.text(MessageId::SourceRenameSourceChanged))
    } else if let Some(reason) = blocked {
        Some(reason)
    } else if unchanged {
        None
    } else {
        tools.plan(messages).as_ref().err().cloned()
    };
    let ready = refusal.is_none() && !unchanged && tools.plan(messages).is_ok();
    let status = refusal.as_deref().map_or(Ok(None), Err);
    let title = messages.text(MessageId::SourceRenameTitle);
    let primary = messages.text(MessageId::SourceRenamePrimary);
    let symbol = messages.text(MessageId::SourceRenameSymbol);
    let new_name_label = messages.text(MessageId::SourceRenameNewName);
    let cancel = messages.text(MessageId::CommonCancel);

    let mut edited = false;
    let choice = CommandForm::new(&title, &primary)
        .cancel_label(&cancel)
        .fit_labels(ctx, &[&symbol, &new_name_label])
        .primary_enabled(ready)
        .status(status)
        .show_over(
            ctx,
            |rows| {
                let field = Id::new(NEW_NAME_FIELD);
                rows.value_mono(&symbol, &query);
                edited = rows
                    .text(&new_name_label, field, &mut replacement, "")
                    .changed();
                if let Some(reach) = reach.as_deref() {
                    rows.derived(reach);
                }
                Some(field)
            },
            |_| {},
        );
    tools.replacement = replacement;
    if edited {
        tools.error = None;
    }
    match choice {
        DialogChoice::Primary => true,
        DialogChoice::Ghost | DialogChoice::Secondary | DialogChoice::Cancelled => {
            code.language_tools = None;
            false
        }
        DialogChoice::None => false,
    }
}

const DECK_NEW_NAME_FIELD: &str = "workbench.rename-symbol.deck-new-name";

/// Rename symbol over the deck: the name under the caret, the new name, and
/// how far a rename of it reaches; or why it refuses, naming the file and
/// line. Enter renames, as one change Undo takes back in every file at once,
/// and gives a tab to each file it changed that has none; Esc and Cancel
/// close.
pub(in crate::workbench) fn render_deck_rename_form(
    cx: &mut crate::workbench::framework::feature::Cx<'_, crate::workbench::code::SourceFeature>,
    ctx: &Context,
) {
    use crate::workbench::documents::netlist_document::references;

    let Some(mut rename) = cx.state.deck_rename.take() else {
        return;
    };
    let messages = cx.wb.messages();
    let unchanged = rename.unchanged();
    let refusal = if !rename.is_current(cx.model, &cx.state.netlist) {
        Some(messages.text(MessageId::SourceRenameDeckChanged))
    } else if let Some(error) = rename.error.clone() {
        Some(error)
    } else if unchanged {
        None
    } else {
        rename.plan().as_ref().err().cloned()
    };
    let ready = refusal.is_none() && !unchanged && rename.plan().is_ok();
    let status = refusal.as_deref().map_or(Ok(None), Err);
    let (places, files) = rename.reach;
    let reach = (places > 0).then(|| {
        messages.format(
            MessageId::SourceRenameReach,
            &[(
                "extent",
                &source_editing::extent_words(messages, places, files),
            )],
        )
    });
    let label = messages.text(rename.caret.kind_words().1);
    let title = messages.text(MessageId::SourceRenameTitle);
    let primary = messages.text(MessageId::SourceRenamePrimary);
    let new_name_label = messages.text(MessageId::SourceRenameNewName);
    let cancel = messages.text(MessageId::CommonCancel);

    let mut replacement = rename.replacement.clone();
    let mut edited = false;
    let choice = CommandForm::new(&title, &primary)
        .cancel_label(&cancel)
        .fit_labels(ctx, &[&label, &new_name_label])
        .primary_enabled(ready)
        .status(status)
        .show_over(
            ctx,
            |rows| {
                let field = Id::new(DECK_NEW_NAME_FIELD);
                rows.value_mono(&label, &rename.caret.written);
                edited = rows
                    .text(&new_name_label, field, &mut replacement, "")
                    .changed();
                if let Some(reach) = reach.as_deref() {
                    rows.derived(reach);
                }
                Some(field)
            },
            |_| {},
        );
    rename.replacement = replacement;
    if edited {
        rename.error = None;
    }
    match choice {
        DialogChoice::Primary => {
            match references::commit_rename(cx.model, &mut cx.state.netlist, &mut rename) {
                Ok(done) => {
                    crate::workbench::documents::netlist_document::show_edited_includes(
                        &cx.state.netlist,
                        &mut cx.state.netlist_open_documents,
                    );
                    cx.wb.prompt(done);
                }
                Err(error) => {
                    rename.error = Some(error);
                    cx.state.deck_rename = Some(rename);
                }
            }
        }
        DialogChoice::Ghost | DialogChoice::Secondary | DialogChoice::Cancelled => {}
        DialogChoice::None => cx.state.deck_rename = Some(rename),
    }
}
