//! The netlist source surface: a selectable, immutable generated view or an
//! editable project-owned document, plus line numbers and diagnostic/diff
//! pips. Full diagnostics are projected by the Code inspector.
//!
//! Diagnostics come from one debounced parse of the buffer with the same
//! resolver the runner uses; the squiggle (underline), gutter pip, and
//! inspector all read that single vector.
//!
//! Every netlist renders through the rope-backed virtual editor, whatever its
//! size. An editor that swapped substrate at a byte threshold would change
//! folding, multi-selection, IME, undo, and completion behaviour at an
//! arbitrary boundary, and the small-document path was the one nothing
//! exercised.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::Ui;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_core::abort_signal::AbortSignal;
use rspice_core::netlist::IncludeResolution;
use rspice_model_library::lookup::ModelLookup;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Problem;
use crate::workbench::code::commands::NetlistEditorRequest;
use crate::workbench::documents::deck_files::{IncludeLine, ReadInclude};
use crate::workbench::state::WorkbenchSession;
use crate::workbench::text_editor::text_editor_commands::show_go_to_line;
use crate::workbench::{MessageCatalog, MessageId};

use super::{
    DiagnosticSeverity, completion,
    diagnostics::{parser_diagnostics, unknown_name_findings},
    highlight,
};
use crate::state::netlist_diagnostics::{
    CheckedInclude, DeckReading, Diagnostic, NetlistDiagnosticCollection,
};
use crate::workbench::text_editor::editor_font;

const CODE_LEFT_PADDING: f32 = 12.0;
/// Seconds of typing silence before the buffer re-parses.
const PARSE_DEBOUNCE: f64 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncludeAccess {
    NativeFilesystem,
    AuthenticatedBundleOnly,
}

const fn platform_include_access() -> IncludeAccess {
    if cfg!(target_arch = "wasm32") {
        IncludeAccess::AuthenticatedBundleOnly
    } else {
        IncludeAccess::NativeFilesystem
    }
}

/// Stable per-document id so cursor, selection, undo, and scroll state do not
/// leak between the generated netlist, a deck, an include or a run's input,
/// over the model and the netlist editor's state.
pub fn editor_id_in(model: &super::Model, netlist: &super::NetlistDocumentState) -> egui::Id {
    let base = egui::Id::new("rspice.netlist.editor.text");
    let root = netlist.front.root_kind();
    let document_id = match root {
        super::NetlistRoot::Generated => model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(|document| document.id()),
        super::NetlistRoot::Deck => netlist.front_deck().map(|deck| deck.tab_id()),
        super::NetlistRoot::Comparison | super::NetlistRoot::RunInput => None,
    };
    // An include file opened beside a deck has one editor, whichever deck's
    // tab it shows with.
    if root == super::NetlistRoot::Deck
        && let (Some(deck), Some(identity)) = (netlist.front_deck(), netlist.front.include())
    {
        return base.with(deck_include_editor(netlist, deck.id, identity));
    }
    match (document_id, netlist.front.include()) {
        (Some(document_id), Some(identity)) => base.with((document_id, identity)),
        (Some(document_id), None) => base.with(document_id),
        (None, Some(identity)) => base.with(("dependency", identity)),
        (None, None) => base.with(match root {
            super::NetlistRoot::Generated => "generated",
            super::NetlistRoot::Deck => "owned",
            super::NetlistRoot::Comparison => "comparison",
            super::NetlistRoot::RunInput => "run-snapshot",
        }),
    }
}

/// The editors of every document the page lists as a tab, over the model,
/// the netlist editor's state and the include tabs the reader has open: each
/// root, each open include, the run's deck and the editor on screen. A
/// comparison is a list of lines, not an editor. These are the editors whose text, caret and undo history are
/// kept while the reader moves between tabs.
pub fn open_editor_ids_in(
    model: &super::Model,
    netlist: &super::NetlistDocumentState,
    open_documents: &std::collections::HashSet<crate::workbench::state::WorkspaceDocumentId>,
) -> Vec<egui::Id> {
    use crate::workbench::state::WorkspaceDocumentId;
    let base = egui::Id::new("rspice.netlist.editor.text");
    let roots = model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .map(|document| document.id())
        .into_iter()
        .chain(netlist.decks.iter().map(|deck| deck.tab_id()));
    let mut open = ["generated", "owned", "run-snapshot"]
        .map(|name| base.with(name))
        .to_vec();
    open.extend(roots.map(|id| base.with(id)));
    open.extend(open_documents.iter().filter_map(|document| match document {
        WorkspaceDocumentId::NetlistDependency {
            root,
            logical_identity,
        } => Some(
            match netlist.decks.iter().find(|deck| deck.tab_id() == *root) {
                Some(deck) => base.with(deck_include_editor(netlist, deck.id, logical_identity)),
                None => base.with((*root, logical_identity.as_str())),
            },
        ),
        _ => None,
    }));
    open.push(editor_id_in(model, netlist));
    open
}

/// What the editor of the include file the deck `deck` names `identity`
/// goes by: the file's key, which no other deck's name for it changes.
fn deck_include_editor(
    netlist: &super::NetlistDocumentState,
    deck: crate::state::DeckId,
    identity: &str,
) -> (
    &'static str,
    crate::workbench::documents::open_decks::FileKey,
) {
    let key = netlist
        .decks
        .key_of(deck, identity)
        .cloned()
        .unwrap_or_else(|| {
            crate::workbench::documents::open_decks::FileKey::Kept(deck, identity.to_owned())
        });
    ("deck-include", key)
}

/// Let go of the editor, and what the page read of its text, of every
/// document no longer in `open`: a closed include tab, or every document of
/// a project closed.
pub fn release_closed_editors(ctx: &egui::Context, open: &[egui::Id]) {
    let owner = egui::Id::new("rspice.netlist.editor.text");
    for closed in
        crate::workbench::text_editor::virtual_text_editor::retain_sessions(ctx, owner, open)
    {
        ctx.data_mut(|data| {
            data.remove::<highlight::SourceComments>(closed.with("source-comments"));
        });
    }
}

/// Render the editor and diagnostics strip over the model, the netlist
/// editor's state, where the page's includes resolved, the runs (for the
/// lines a run edited) and the workbench session. Returns the source well,
/// for its right-click menu.
pub fn show(
    ui: &mut Ui,
    model: &mut super::Model,
    netlist: &mut super::NetlistDocumentState,
    include_resolutions: &BTreeMap<String, IncludeResolution>,
    runs: &RunsState,
    workbench: &mut WorkbenchSession,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let editable = super::active_netlist_source_is_editable_in(model, netlist);
    let editor_id = editor_id_in(model, netlist);

    refresh_diagnostics(
        ui,
        model,
        netlist,
        include_resolutions,
        workbench.messages(),
    );
    super::references::settle_deck_references(model, netlist, workbench);
    // Hover, completion and the navigator read the project index of the deck
    // as it stands; its build starts once the text changes, off this thread.
    super::language::project_index_in(ui.ctx(), model, netlist);

    // Popover keys (⇥, ↑↓, Esc) must be consumed before the editor so
    // an open popover owns them, unless the editor's right-click menu is
    // open: then they are the menu's, Escape to close it and the arrows to
    // step its rows, and neither the popover nor the signature hint takes
    // them.
    let menu_open =
        crate::workbench::text_editor::virtual_text_editor::context_menu_open(ui.ctx(), editor_id);
    let completion_keys = if editable {
        completion::consume_keys(ui, netlist, editor_id, menu_open)
    } else {
        // Generated output owns no editor state. Close a popover that may have
        // survived a transition away from an owned source document.
        netlist.close_completion();
        completion::CompletionKeys::default()
    };
    // An open signature hint answers Escape too, before the editor takes
    // the key.
    if netlist.signature_help.open
        && !menu_open
        && ui
            .ctx()
            .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        netlist.signature_help.open = false;
    }
    super::value_at_caret::take_escape(ui.ctx(), editor_id, menu_open);

    // Document well backdrop.
    let well = ui.available_rect_before_wrap();
    ui.painter().rect_filled(well, 0.0, c.bg_inset);

    let text_size = editor_font::text_size(ui.ctx());
    let font = theme::mono(text_size, FontWeight::Regular);
    let diagnostics = Arc::clone(&netlist.diagnostics);
    // Each finding is marked under what it is about, read once per check.
    let problems = problem_marks_in(
        ui.ctx(),
        editor_id,
        netlist,
        &model.simulation.source.netlist_content,
    );
    // So is the line the deck was refused for or its run stopped at, unless
    // the check marks it.
    let stopped = super::run_refusal::stopped_mark(
        ui.ctx(),
        editor_id.with("stopped-mark"),
        netlist,
        runs.manual_run.stopped_at.as_ref(),
        &model.simulation.source.netlist_content,
    )
    .filter(|stopped| {
        let line = stopped.mark.line;
        diagnostics.severity_for_line(line) != Some(DiagnosticSeverity::Error)
    });
    let problems = match &stopped {
        Some(stopped) => problems.iter().cloned().chain([stopped.clone()]).collect(),
        None => problems,
    };
    let severity_of = |line: usize| {
        let stopped = stopped.as_ref().filter(|stopped| stopped.mark.line == line);
        stopped
            .map(|stopped| stopped.severity)
            .or_else(|| diagnostics.severity_for_line(line))
    };
    let marks = problems
        .iter()
        .map(|problem| problem.mark.clone())
        .collect::<Vec<_>>();
    super::start_changed_lines(ui.ctx(), model, netlist, runs);
    let unmarked = std::collections::HashSet::new();
    let edited_lines = super::marked_deck(netlist)
        .and_then(|deck| runs.manual_run.last_of(deck))
        .map_or(&unmarked, |last| &last.edited_lines);
    let net_marks = super::cross_probe::net_marks(model, netlist).to_vec();
    let cross_probe_line = (netlist.front.shows_generated())
        .then_some(netlist.cross_probe_line)
        .flatten()
        .map(|line| line.saturating_sub(1));

    // How the engine reads the shown text decides its comments and the
    // marker Toggle comment writes.
    let shown_source = super::dialect::shown_source_in(model, netlist).unwrap_or_default();
    let comments_id = editor_id.with("source-comments");
    let mut source_comments = ui
        .ctx()
        .data_mut(|data| data.remove_temp::<highlight::SourceComments>(comments_id))
        .unwrap_or_default();

    // Take the buffer out so the layouter and the post-edit bookkeeping
    // don't fight over `model`.
    let mut buffer = std::mem::take(&mut model.simulation.source.netlist_content);
    if let (Some(line), Some(column)) = (netlist.requested_line, netlist.requested_column.take()) {
        let before = buffer
            .as_str()
            .split_inclusive('\n')
            .take(line.saturating_sub(1))
            .map(|line| line.chars().count())
            .sum::<usize>();
        crate::workbench::text_editor::text_editor_commands::queue_caret_char_index(
            ui.ctx(),
            editor_id,
            before + column.saturating_sub(1),
        );
    }
    if std::mem::take(&mut netlist.keyboard_wanted) {
        ui.memory_mut(|memory| memory.request_focus(editor_id));
    }
    let requested_line = netlist
        .requested_line
        .take()
        .or_else(|| show_go_to_line(ui, editor_id, || buffer.line_count(), workbench.messages()));

    let changed;
    let cursor_line;
    let cursor_column;
    let cursor_char_index;
    let selected_byte_range;
    let hover_char_index;
    let hovered_problem_line;
    let clicked_problem_line;
    let editor_response;
    let anchor;
    let unanswered_history;
    let view;
    let paste_refused;
    let refused_edit;
    let new_step;
    // The first time a document draws after a launch, its editor shows it
    // as the last launch left it.
    let front = netlist.front.clone();
    super::session::hand_back_view(ui.ctx(), netlist, &front, editor_id);

    {
        let messages = workbench.messages();
        let accessible_label = messages.text(if editable {
            MessageId::EditorProjectSpiceNetlistEditor
        } else {
            match netlist.front.root_kind() {
                super::NetlistRoot::Generated => MessageId::EditorGeneratedSpiceNetlistViewer,
                super::NetlistRoot::Deck => MessageId::EditorProjectSpiceNetlistViewer,
                super::NetlistRoot::Comparison => MessageId::EditorGeneratedSpiceComparisonViewer,
                super::NetlistRoot::RunInput => MessageId::EditorRunSnapshotSpiceNetlistViewer,
            }
        });
        let style = crate::workbench::text_editor::virtual_text_editor::VirtualEditorStyle {
            accessible_label: &accessible_label,
            messages,
            font: font.clone(),
            line_height: editor_font::line_height(text_size),
            gutter_width: editor_font::gutter_width(text_size),
            code_left_padding: CODE_LEFT_PADDING,
            background: c.bg_inset,
            hover_background: c.bg_hover,
            active_background: c.accent.gamma_multiply(0.075),
            selection_background: c.accent.gamma_multiply(0.28),
            text: c.text,
            text_dim: c.text_dim,
            text_faint: c.text_faint,
            border: c.border,
            accent: c.accent,
            error: c.err,
            warning: c.warn,
            edited_lines,
            cross_probe_line,
            marks: &marks,
            marks_outdated: false,
            occurrences: &net_marks,
            owner_history: false,
            find_in_files: false,
        };
        // Read as what it is, with its caret, selection and marks as ever.
        let kept_build = super::kept_build_in_front(model, netlist);
        // The buffer holds the rope the editor gave it at the editor's
        // revision, so the editor takes it back as it left it: shared, with
        // nothing copied or compared.
        let mut text = buffer.snapshot();
        let output = crate::workbench::text_editor::virtual_text_editor::show_virtual_text_editor(
            ui,
            editor_id,
            &mut text,
            editable,
            shown_source.syntax(),
            requested_line,
            &style,
            |ui, row, font| {
                if kept_build {
                    return highlight::plain_job(row.text, font, c.text_dim);
                }
                // Coloured from the line's start, then cut to the part shown.
                let (line, comments) = source_comments.on_line(ui.ctx(), row, &shown_source);
                row.shown_part(&line, highlight::layout_job(&line, &comments, font, &c))
            },
            |logical_line| severity_of(logical_line).and_then(diagnostic_problem),
            |logical_line| {
                severity_of(logical_line).map(|severity| {
                    messages.format(
                        MessageId::EditorAccessibleLineSeverity,
                        &[(
                            "severity",
                            &messages.text(match severity {
                                DiagnosticSeverity::Hint => MessageId::EditorAccessibleSeverityHint,
                                DiagnosticSeverity::Info => {
                                    MessageId::EditorAccessibleSeverityInformation
                                }
                                DiagnosticSeverity::Warning => {
                                    MessageId::EditorAccessibleSeverityWarning
                                }
                                DiagnosticSeverity::Error => {
                                    MessageId::EditorAccessibleSeverityError
                                }
                            }),
                        )],
                    )
                })
            },
        );
        changed = output.changed;
        // A change that made a step of the editor's history is an edit; one
        // that made none either joined the last step, as the next letter of
        // a word does, or took one, as Undo and Redo do.
        new_step = changed && !output.joins_last_step;
        if changed {
            buffer.set_snapshot(&text);
        }
        // Where the caret and the selection stand in bytes, read from the
        // editor's rope rather than counted from the deck's first character.
        let rope = text.rope();
        let byte_of = |char_index: usize| rope.char_to_byte(char_index.min(rope.len_chars()));
        let caret_byte = byte_of(output.cursor_char_index);
        selected_byte_range = output.selected_char_range.and_then(|(start, end)| {
            let (start, end) = (start.min(end), start.max(end));
            (start < end).then(|| byte_of(start)..byte_of(end))
        });
        cursor_line = output.cursor_line;
        cursor_column = output.cursor_column;
        cursor_char_index = output.cursor_char_index;
        hover_char_index = output.hover_char_index;
        hovered_problem_line = output.hovered_problem_line;
        clicked_problem_line = output.clicked_problem_line;
        unanswered_history = output.unanswered_history;
        view = output.view;
        paste_refused = output.paste_refused;
        refused_edit = output.refused_edit;
        editor_response = output.response.clone();
        anchor = completion::CompletionAnchor {
            focused: output.response.has_focus(),
            caret_char_index: output.cursor_char_index,
            caret_byte,
            changed: output.changed,
            screen_position: output.caret_anchor,
        };
    }
    // The caret's line reads as the page draws it: nothing is offered where
    // it is drawn as a comment or a title.
    let caret_reading = editable.then(|| {
        let caret = anchor.caret_byte.min(buffer.len());
        let line = buffer.slice(buffer.line_start_at(caret)..buffer.line_end_at(caret));
        let line = line.strip_suffix('\r').unwrap_or(&line);
        let (kind, comments) =
            source_comments.on_text_line(buffer.revision(), cursor_line, line, &shown_source);
        completion::CaretReading {
            kind,
            line_index: cursor_line,
            comments,
        }
    });
    ui.ctx()
        .data_mut(|data| data.insert_temp(comments_id, source_comments));

    super::session::keep_view(netlist, &front, view);
    let now = ui.input(|input| input.time);
    netlist.cursor_line = cursor_line;
    netlist.cursor_char_index = cursor_char_index;
    netlist.selected_byte_range = selected_byte_range;

    // The right-click menu, open over the editor or opening in this frame,
    // closes the completion list and the signature hint, so no two popups
    // overlap; the list stays closed until it is typed up again, as Escape
    // leaves it.
    if crate::workbench::text_editor::virtual_text_editor::context_menu_open(ui.ctx(), editor_id)
        || editor_response.secondary_clicked()
    {
        netlist.close_completion();
        netlist.signature_help.open = false;
    }

    // Completion is an edit and therefore exists only for project-owned
    // source. The editor makes it, as a step of its own history, and the
    // frame it lands in commits it as it commits typing.
    if let Some(reading) = &caret_reading
        && let Some((range, text)) = completion::show(
            ui,
            netlist,
            anchor,
            &buffer,
            reading,
            completion_keys,
            workbench.messages(),
        )
    {
        completion::accept(ui, editor_id, range, text);
    }
    show_signature_help(ui, netlist, editor_id, anchor, workbench.messages());

    // All editor writes pass through the ownership guard, which the shell
    // runs once the page has drawn, before anything else the frame raised.
    // Even if a future UI path reports a change for read-only content, it
    // cannot implicitly create `workspace.netlist_source`.
    if changed {
        workbench.outbox.push(NetlistEditorRequest::Commit {
            front: netlist.front.clone(),
            cursor_line,
            now,
            new_step,
        });
    }
    // The buffer was taken at the beginning of the frame. What the guard
    // refuses is shown until the next frame draws the project's deck again.
    model.simulation.source.netlist_content = buffer;
    // Signature help asked for from a menu opens at the caret once the menu
    // has closed and the keyboard is back in the editor, which it is given;
    // it reads the deck, so not before the buffer is back. The hint shows
    // from the next frame.
    if workbench
        .outbox
        .peek::<super::language::ShowSignatureAtCaret>()
        .is_some()
        && !crate::workbench::text_editor::virtual_text_editor::context_menu_open(
            ui.ctx(),
            editor_id,
        )
    {
        if anchor.focused {
            let _ = workbench
                .outbox
                .take::<super::language::ShowSignatureAtCaret>();
            match super::language::show_signature_help_at_cursor(
                model,
                netlist,
                workbench.messages(),
            ) {
                Ok(said) => workbench.prompt(said),
                Err(refusal) => super::say_at_caret(workbench, refusal),
            }
        } else {
            ui.ctx()
                .memory_mut(|memory| memory.request_focus(editor_id));
        }
    }
    // What the caret stands on is read once it has moved, so the editor's
    // menu and the commands it offers read the name rather than the deck.
    super::cross_probe::follow_caret(ui.ctx(), model, netlist, cursor_line, cursor_column);
    super::value_at_caret::show(
        ui,
        model,
        netlist,
        workbench,
        editor_id,
        anchor,
        editor_response.interact_rect,
    );
    if paste_refused {
        let messages = workbench.messages();
        let refusal = crate::workbench::text_editor::virtual_text_editor::paste_refused_text(
            ui.ctx(),
            messages,
        );
        model.report_failure(
            messages.text(crate::workbench::MessageId::NetlistNothingPastedTitle),
            refusal,
        );
    }
    // Text typed into a tab that cannot be edited changes nothing, and the
    // notice says why.
    if refused_edit && let Some(why) = read_only_reason(model, netlist, workbench.messages()) {
        workbench.prompt_warning(why);
    }
    // The editor's history starts again whenever the document is replaced
    // underneath it, so once it is spent the next older step is the
    // netlist's own: a replace-all or a rename.
    if let Some(step) = unanswered_history {
        workbench
            .outbox
            .push(NetlistEditorRequest::StepHistory(step));
    }
    // A marked problem under the pointer is what the reader is pointing at.
    // A value the deck actually answers outranks the project symbol, and so
    // does the parser's word that a line is not read: the project symbol
    // would name that line's definition as if it bound something. A token
    // that resolves to neither still says so, so a hover never goes silent.
    // A mark in the margin points at every problem on its line, and a click
    // on it takes the caret to the worst of them.
    let on_line = |line: usize| {
        let mut on_line = problems
            .iter()
            .filter(|problem| problem.mark.line == line)
            .collect::<Vec<_>>();
        on_line.sort_by_key(|problem| std::cmp::Reverse(problem.severity));
        on_line
    };
    if let Some(problem) = clicked_problem_line.and_then(|line| on_line(line).first().copied()) {
        crate::workbench::text_editor::text_editor_commands::queue_caret_position(
            ui.ctx(),
            editor_id,
            problem.mark.line + 1,
            problem.mark.columns.start + 1,
        );
        ui.memory_mut(|memory| memory.request_focus(editor_id));
    }
    let hovered_problems = hover_char_index
        .map(|index| {
            let content = &model.simulation.source.netlist_content;
            let byte = content.byte_of_char(index).unwrap_or(content.len());
            problems
                .iter()
                .filter(|problem| {
                    problem.bytes.contains(&byte)
                        || (problem.bytes.is_empty() && problem.bytes.start == byte)
                })
                .collect::<Vec<_>>()
        })
        .or_else(|| hovered_problem_line.map(on_line))
        .unwrap_or_default();
    if !hovered_problems.is_empty() {
        editor_response.clone().on_hover_ui_at_pointer(|ui| {
            let messages = workbench.messages();
            for problem in hovered_problems {
                let severity = messages.text(match problem.severity {
                    DiagnosticSeverity::Error => MessageId::SourceDiagnosticSeverityError,
                    DiagnosticSeverity::Warning => MessageId::SourceDiagnosticSeverityWarning,
                    DiagnosticSeverity::Info => MessageId::SourceDiagnosticSeverityInformation,
                    DiagnosticSeverity::Hint => MessageId::SourceDiagnosticSeverityHint,
                });
                let heading = messages.format(
                    MessageId::SourceDiagnosticHoverPlace,
                    &[
                        ("severity", &severity),
                        ("line", &(problem.mark.line + 1).to_string()),
                    ],
                );
                crate::workbench::documents::source_editing::finding_tip(
                    ui,
                    heading,
                    &problem.message,
                    &c,
                );
            }
        });
    } else if let Some(card) = hover_char_index.and_then(|index| {
        super::value_at_caret::hover_card_at(
            ui.ctx(),
            model,
            netlist,
            workbench.messages(),
            &[index],
            false,
        )
    }) {
        editor_response
            .clone()
            .on_hover_ui_at_pointer(|ui| card.ui(ui));
    }
    editor_response
}

/// Why the tab in front cannot be edited: what it shows, and where to make
/// the change instead. `None` for a deck's own files.
fn read_only_reason(
    model: &super::Model,
    netlist: &super::NetlistDocumentState,
    messages: MessageCatalog,
) -> Option<String> {
    match &netlist.front {
        super::NetlistTab::Generated => Some(messages.text(MessageId::NetlistGeneratedNotEditable)),
        super::NetlistTab::Include { deck: None, path } => {
            let file = super::active_dependency_in(model, netlist).map_or_else(
                || path.clone(),
                |dependency| dependency.locator().display_name().to_owned(),
            );
            Some(messages.format(
                MessageId::NetlistGeneratedIncludeNotEditable,
                &[("file", &file)],
            ))
        }
        super::NetlistTab::RunInput { .. } => {
            Some(messages.text(MessageId::NetlistRunInputNotEditable))
        }
        super::NetlistTab::Compare { .. } => {
            Some(messages.text(MessageId::NetlistComparisonNotEditable))
        }
        super::NetlistTab::Deck(_) | super::NetlistTab::Include { deck: Some(_), .. } => None,
    }
}

/// The marks the editor drew last, with the revision and the findings they
/// were read from. The findings are held weakly, so their address names them
/// for as long as the marks are kept.
pub(super) type HeldProblemMarks = (
    u64,
    std::sync::Weak<NetlistDiagnosticCollection>,
    Arc<[super::diagnostics::ProblemMark]>,
);

/// Where the editor `editor_id` keeps the marks it drew.
fn problem_marks_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("problem-marks")
}

/// The findings of the shown text as the editor marks them, read once per
/// check of the text rather than once per frame.
fn problem_marks_in(
    ctx: &egui::Context,
    editor_id: egui::Id,
    netlist: &super::NetlistDocumentState,
    buffer: &crate::state::RevisedText,
) -> Arc<[super::diagnostics::ProblemMark]> {
    let id = problem_marks_id(editor_id);
    let current = |(revision, collection, _): &HeldProblemMarks| {
        *revision == netlist.revision
            && std::sync::Weak::ptr_eq(collection, &Arc::downgrade(&netlist.diagnostics))
    };
    if let Some(held) = ctx.data(|data| data.get_temp::<HeldProblemMarks>(id))
        && current(&held)
    {
        return held.2;
    }
    // The check that found them marked them on its own thread; marks are
    // worked out here only for findings that came another way.
    let marks = match netlist.checked_marks.clone() {
        Some(checked) if current(&checked) => checked.2,
        _ => {
            super::diagnostics::problem_marks(&netlist.diagnostics, buffer, netlist.revision).into()
        }
    };
    let held = (
        netlist.revision,
        Arc::downgrade(&netlist.diagnostics),
        Arc::clone(&marks),
    );
    ctx.data_mut(|data| data.insert_temp::<HeldProblemMarks>(id, held));
    marks
}

/// The byte of `text` its character `char_index` starts at.
fn show_signature_help(
    ui: &mut Ui,
    netlist: &mut super::NetlistDocumentState,
    editor_id: egui::Id,
    anchor: completion::CompletionAnchor,
    messages: crate::workbench::MessageCatalog,
) {
    if !netlist.signature_help.open {
        return;
    }
    if netlist.signature_help.revision != netlist.revision
        || netlist.signature_help.cursor_char_index != anchor.caret_char_index
        || !anchor.focused
    {
        netlist.signature_help.open = false;
        return;
    }
    let Some(mut position) = anchor.screen_position else {
        netlist.signature_help.open = false;
        return;
    };
    let viewport = ui.ctx().content_rect().shrink(8.0);
    position.x = position
        .x
        .min(viewport.right() - 320.0)
        .max(viewport.left());
    position.y = (position.y + 6.0)
        .min(viewport.bottom() - 80.0)
        .max(viewport.top());
    egui::Area::new(editor_id.with("signature-help"))
        .order(egui::Order::Foreground)
        .fixed_pos(position)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(300.0);
                ui.set_max_width(360.0);
                ui.label(egui::RichText::new(&netlist.signature_help.title).strong());
                ui.label(&netlist.signature_help.detail);
                ui.weak(messages.text(crate::workbench::MessageId::NetlistSignatureHelpHint));
            });
        });
}

/// Commit the text the editor left as the model's netlist source at the
/// end of its frame over `front`, typed on `cursor_line` at input time
/// `now`, and mark the lines it changed against the run's baseline when the
/// deck itself is in front. An edit to a document no longer in front is
/// not the one in front's to take. A `new_step` of the editor's history, an
/// edit rather than an Undo or Redo, leaves nothing of the page's history to
/// redo in the file.
pub fn commit_edit(
    model: &mut super::Model,
    netlist: &mut super::NetlistDocumentState,
    runs: &mut RunsState,
    front: &super::NetlistTab,
    cursor_line: usize,
    now: f64,
    new_step: bool,
) {
    if netlist.front != *front {
        return;
    }
    // Only the open deck and its open includes take an edit: the generated
    // netlist, a comparison and a run's input are read-only.
    if !super::keep_editor_text(model, netlist, true) {
        return;
    }
    if new_step {
        super::drop_redo_in_front(netlist);
    }
    netlist.last_edit_time = now;
    netlist.typed_revision = Some(netlist.revision);
    // The line typed on is marked at once; the diff that marks the rest is
    // worked out away from the frame.
    if let Some(last) =
        super::marked_deck(netlist).and_then(|deck| runs.manual_run.last_of_mut(deck))
    {
        last.edited_lines.insert(cursor_line);
        super::mark_changed_lines(model, netlist, runs);
    }
}

/// The gutter mark a diagnostic earns: a warning or an error, and nothing for
/// a note or a hint.
fn diagnostic_problem(severity: DiagnosticSeverity) -> Option<Problem> {
    match severity {
        DiagnosticSeverity::Error => Some(Problem::Failure),
        DiagnosticSeverity::Warning => Some(Problem::Warning),
        DiagnosticSeverity::Info | DiagnosticSeverity::Hint => None,
    }
}

/// Keep the findings of the text before for Problems and history, but mark
/// them stale so they never decorate newer bytes. Findings already marked
/// are left as they are: every frame until the next check reports asks, and
/// a collection written again is a new one to whatever was read from it,
/// such as the editor's marks.
fn mark_findings_stale(diagnostics: &mut Arc<NetlistDiagnosticCollection>) {
    let unmarked = diagnostics.iter().any(|diagnostic| {
        diagnostic.canonical.currentness
            != rspice_vocabulary::diagnostics::DiagnosticCurrentness::StaleSource
    });
    if unmarked {
        Arc::make_mut(diagnostics).mark_all_stale();
    }
}

/// Debounced check of the shown source: the squiggles, pips, and strip all
/// derive from its one result. Once typing pauses, the text as it stands is
/// checked away from the editor's thread. Until that check reports, the
/// findings of the text before are kept, marked stale so they never mark the
/// newer text; a check of a text the editor has moved past is stopped and
/// what it found is dropped. Findings are worded in `messages`.
fn refresh_diagnostics(
    ui: &Ui,
    model: &super::Model,
    netlist: &mut super::NetlistDocumentState,
    include_resolutions: &BTreeMap<String, IncludeResolution>,
    messages: crate::workbench::MessageCatalog,
) {
    let revision = netlist.revision;
    let basis = CheckBasis::of(model, netlist);
    if let Some(checked) = netlist.live_check.take_finished() {
        receive_check(netlist, &basis, checked);
    }
    if netlist.diag_revision == Some(revision) && netlist.diag_basis == basis {
        return;
    }
    netlist.live_check.stop_unless(revision, &basis);
    if netlist.diag_revision.is_some() {
        mark_findings_stale(&mut netlist.diagnostics);
    }
    // A deck whose language features are off is checked when Run or Check
    // asks, not as it is typed.
    if netlist.shown_language_off() {
        return;
    }
    if netlist.live_check.is_checking(revision, &basis) {
        return;
    }
    let now = ui.input(|input| input.time);
    let settled = now - netlist.last_edit_time >= PARSE_DEBOUNCE;
    if !settled && netlist.diag_revision.is_some() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
        return;
    }
    let check = SourceCheck::of(model, netlist, include_resolutions, revision, messages);
    let wake = ui.ctx().clone();
    netlist
        .live_check
        .start(check, move || wake.request_repaint());
    // The application's tests read what a frame's text was found to hold in
    // that same frame.
    #[cfg(any(test, feature = "test-support"))]
    if !netlist.live_check.detached {
        netlist.live_check.wait();
    }
    if let Some(checked) = netlist.live_check.take_finished() {
        receive_check(netlist, &basis, checked);
    }
}

/// Run and Check can leave the editor hidden. Take the worker's answer
/// even then, checking the same revision and lookup basis as the editor.
pub(crate) fn poll_findings(model: &super::Model, netlist: &mut super::NetlistDocumentState) {
    if let Some(checked) = netlist.live_check.take_finished() {
        let basis = CheckBasis::of(model, netlist);
        receive_check(netlist, &basis, checked);
    }
}

/// A check may parse every included file. On desktop, let the editor's
/// live check do this without holding up Run or waiting for another paint
/// of the editor. Headless and single-threaded hosts need the answer now.
pub(crate) fn bring_findings_current(
    model: &super::Model,
    netlist: &mut super::NetlistDocumentState,
    include_resolutions: &BTreeMap<String, IncludeResolution>,
    messages: crate::workbench::MessageCatalog,
) {
    let revision = netlist.revision;
    let basis = CheckBasis::of(model, netlist);
    netlist.live_check.stop_unless(revision, &basis);
    let away = crate::workbench::documents::deck_files::reads_decks_away();
    if !away {
        netlist.live_check.wait();
    }
    if let Some(checked) = netlist.live_check.take_finished() {
        receive_check(netlist, &basis, checked);
    }
    if netlist.diag_revision == Some(revision) && netlist.diag_basis == basis {
        return;
    }
    if away {
        mark_findings_stale(&mut netlist.diagnostics);
        if !netlist.live_check.is_checking(revision, &basis) {
            let check = SourceCheck::of(model, netlist, include_resolutions, revision, messages);
            netlist.live_check.start(
                check,
                crate::workbench::documents::deck_files::wake_deck_frame,
            );
        }
    } else {
        let checked = SourceCheck::of(model, netlist, include_resolutions, revision, messages)
            .run(&rspice_core::abort_signal::NoAbort);
        publish_check(netlist, checked);
    }
}

/// Take what a check found: shown when it read the text as it stands
/// through `basis`, what it reads besides the text as that stands, dropped
/// when either has moved on since.
fn receive_check(
    netlist: &mut super::NetlistDocumentState,
    basis: &CheckBasis<'_>,
    checked: CheckedSource,
) {
    if checked.revision == netlist.revision && checked.basis == *basis {
        publish_check(netlist, checked);
    }
}

/// Validate the visible source as it stands and publish the result, bound to
/// `revision`, over the model, the netlist editor's state and where the
/// page's includes resolved, its findings worded in `messages`. It runs
/// here, on the caller's thread.
#[cfg(test)]
fn validate_visible_source_in(
    model: &super::Model,
    netlist: &mut super::NetlistDocumentState,
    include_resolutions: &BTreeMap<String, IncludeResolution>,
    revision: u64,
    messages: crate::workbench::MessageCatalog,
) {
    let checked = SourceCheck::of(model, netlist, include_resolutions, revision, messages)
        .run(&rspice_core::abort_signal::NoAbort);
    publish_check(netlist, checked);
}

/// Make what a check found the findings, symbols and line readings of the
/// text it read.
fn publish_check(netlist: &mut super::NetlistDocumentState, checked: CheckedSource) {
    netlist.diag_basis = checked.basis;
    // A check that could not read an include keeps the reading of the last
    // one that could, so a slip while typing does not flip the cell.
    let reading = checked.reading.or_else(|| netlist.diagnostics.reading());
    netlist.diagnostics = Arc::new(
        checked
            .diagnostics
            .with_reading(reading)
            .with_includes(checked.includes.map_or_else(|| Arc::from([]), Arc::from)),
    );
    // The files the deck's include lines read, once they read otherwise,
    // and the deck weighed again with them: their indexes are the deck's,
    // unless the reader chose to index it anyway.
    if let Some((id, read)) = checked.read_includes
        && let Some(deck) = netlist.decks.get_mut(id)
        && !Arc::ptr_eq(&deck.read_includes, &read)
    {
        deck.read_includes = read;
        let weighed = !deck.indexed_anyway;
        if weighed {
            crate::workbench::documents::deck_memory::weigh(&mut netlist.decks, id);
        }
    }
    if let Some(symbols) = checked.symbols {
        netlist.symbols = symbols;
    }
    if let Some(reading) = checked.root_reading {
        netlist.root_reading = reading.map(|reading| (checked.revision, Arc::new(reading)));
    }
    netlist.dialect_hint = checked.dialect_hint;
    netlist.checked_marks = Some((
        checked.revision,
        Arc::downgrade(&netlist.diagnostics),
        checked.marks,
    ));
    netlist.missing_file_lines = checked.missing_file_lines;
    netlist.diag_revision = Some(checked.revision);
    netlist.drop_restated_refusal();
}

/// What a check reads besides the text: the library folders its includes
/// are found through and, for the generated netlist, where a run of it looks
/// up the models and subcircuits its lines name beyond them, the project's
/// model files with the sections the test reads and the RSpice library. A
/// check through another of either stales the findings as an edit does.
#[derive(Clone, Default)]
pub(super) struct CheckBasis<'a> {
    library_folders: std::borrow::Cow<'a, [PathBuf]>,
    /// How many times a file the deck reads that no tab holds changed on
    /// disk: a check from before the last change read it as it was.
    reads_changed: u64,
    /// Made again only when what it is made from changes, so one made from
    /// the same is the same.
    definitions: Option<Arc<ModelLookup>>,
}

impl<'a> CheckBasis<'a> {
    /// What a check of the source in front of `netlist` reads, as `model`
    /// stands.
    fn of(model: &'a super::Model, netlist: &super::NetlistDocumentState) -> Self {
        Self {
            library_folders: std::borrow::Cow::Borrowed(model.library_folders()),
            reads_changed: netlist.reads_changed,
            definitions: (netlist.front.root_kind() == super::NetlistRoot::Generated)
                .then(|| model.model_lookup()),
        }
    }

    fn into_owned(self) -> CheckBasis<'static> {
        CheckBasis {
            library_folders: std::borrow::Cow::Owned(self.library_folders.into_owned()),
            reads_changed: self.reads_changed,
            definitions: self.definitions,
        }
    }
}

impl PartialEq<CheckBasis<'_>> for CheckBasis<'_> {
    fn eq(&self, other: &CheckBasis<'_>) -> bool {
        self.library_folders == other.library_folders
            && self.reads_changed == other.reads_changed
            && match (&self.definitions, &other.definitions) {
                (Some(held), Some(other)) => Arc::ptr_eq(held, other),
                (held, other) => held.is_none() && other.is_none(),
            }
    }
}

impl std::fmt::Debug for CheckBasis<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CheckBasis")
            .field("library_folders", &self.library_folders)
            .field("reads_changed", &self.reads_changed)
            .field("definitions", &self.definitions.is_some())
            .finish()
    }
}

/// The live check of the shown source, run away from the editor's thread.
/// One runs at a time: the check of a newer text stops the one before, and
/// waits for it to give up its turn; a check stopped before its turn came
/// gives it up unread, so however fast the text changes, one check reads it
/// and the latest wins. What a stopped check found is never received. The
/// browser build has no threads and checks in place.
#[derive(Clone, Default)]
pub(super) struct LiveCheck {
    #[cfg(not(target_arch = "wasm32"))]
    running: Option<RunningCheck>,
    /// The turn the one check that reads the text holds while it reads.
    #[cfg(not(target_arch = "wasm32"))]
    turn: Arc<std::sync::Mutex<()>>,
    /// The checks that took their turn, and the most that read at once.
    #[cfg(test)]
    turns: Arc<CheckTurns>,
    /// A check that finished before a frame took it.
    finished: Option<CheckedSource>,
    /// Whether a frame leaves the check it starts running, as the
    /// application does. A test that leaves it so reads what was found
    /// once it reports; the rest read it in the frame that starts it.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) detached: bool,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct RunningCheck {
    revision: u64,
    basis: CheckBasis<'static>,
    stop: Arc<rspice_core::abort_signal::AtomicAbort>,
    receiver: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<CheckedSource>>>,
}

/// How many checks took their turn to read the text, and the most that
/// read it at once.
#[cfg(test)]
#[derive(Debug, Default)]
struct CheckTurns {
    taken: std::sync::atomic::AtomicUsize,
    reading: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl CheckTurns {
    fn enter(&self) {
        use std::sync::atomic::Ordering;
        self.taken.fetch_add(1, Ordering::SeqCst);
        let reading = self.reading.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(reading, Ordering::SeqCst);
    }

    fn leave(&self) {
        self.reading
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl std::fmt::Debug for LiveCheck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(target_arch = "wasm32"))]
        let running = self.running.as_ref().map(|running| running.revision);
        #[cfg(target_arch = "wasm32")]
        let running = None::<u64>;
        formatter
            .debug_struct("LiveCheck")
            .field("running", &running)
            .field(
                "finished",
                &self.finished.as_ref().map(|done| done.revision),
            )
            .finish()
    }
}

impl LiveCheck {
    /// Whether the check of `revision` through `basis` is running.
    fn is_checking(&self, revision: u64, basis: &CheckBasis<'_>) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.running
                .as_ref()
                .is_some_and(|running| running.revision == revision && running.basis == *basis)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (revision, basis);
            false
        }
    }

    /// Stop a running check of any text but `revision` through `basis`.
    fn stop_unless(&mut self, revision: u64, basis: &CheckBasis<'_>) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(running) = self
            .running
            .take_if(|running| running.revision != revision || running.basis != *basis)
        {
            running.stop.set();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (revision, basis);
    }

    /// Start `check`, stopping any check running; `wake` is called when it
    /// is done.
    fn start(&mut self, check: SourceCheck, wake: impl FnOnce() + Send + 'static) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::{Mutex, mpsc};

            if let Some(running) = self.running.take() {
                running.stop.set();
            }
            let stop = Arc::new(rspice_core::abort_signal::AtomicAbort::new());
            let (sender, receiver) = mpsc::channel();
            let (revision, basis) = (check.revision, check.basis.clone());
            let stopped = Arc::clone(&stop);
            let turn = Arc::clone(&self.turn);
            #[cfg(test)]
            let turns = Arc::clone(&self.turns);
            let spawned = std::thread::Builder::new()
                .name("netlist-check".to_owned())
                .spawn(move || {
                    // The check before, stopped, reads on until it sees so;
                    // this one reads once it has, unless it was stopped too.
                    let _turn = turn
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if stopped.is_aborted() {
                        return;
                    }
                    #[cfg(test)]
                    turns.enter();
                    let checked = check.run(&stopped);
                    #[cfg(test)]
                    turns.leave();
                    if sender.send(checked).is_ok() {
                        wake();
                    }
                });
            if spawned.is_ok() {
                self.running = Some(RunningCheck {
                    revision,
                    basis,
                    stop,
                    receiver: Arc::new(Mutex::new(receiver)),
                });
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = wake;
            self.finished = Some(check.run(&rspice_core::abort_signal::NoAbort));
        }
    }

    /// What a check found, once it is done.
    fn take_finished(&mut self) -> Option<CheckedSource> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(running) = self.running.take() {
            use std::sync::mpsc::TryRecvError;

            match running
                .receiver
                .lock()
                .map_or(Err(TryRecvError::Disconnected), |receiver| {
                    receiver.try_recv()
                }) {
                Ok(checked) => self.finished = Some(checked),
                Err(TryRecvError::Empty) => self.running = Some(running),
                Err(TryRecvError::Disconnected) => {}
            }
        }
        self.finished.take()
    }

    /// Wait for the running check to finish.
    fn wait(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(running) = self.running.take() {
            let received = running
                .receiver
                .lock()
                .ok()
                .and_then(|receiver| receiver.recv().ok());
            if received.is_some() {
                self.finished = received;
            }
        }
    }
}

/// What a check found in one revision of the shown source.
#[derive(Clone)]
struct CheckedSource {
    revision: u64,
    basis: CheckBasis<'static>,
    diagnostics: NetlistDiagnosticCollection,
    /// The symbols the source defines; absent when the parse did not
    /// complete, so the last ones found stand.
    symbols: Option<Vec<completion::SymbolEntry>>,
    /// The lines of the source the parse did not read; absent when the
    /// check stopped before the parse and says nothing of them.
    root_reading: Option<Option<rspice_core::netlist::RootReading>>,
    /// How the engine read the text; absent when the check could not read
    /// it, so the last reading stands.
    reading: Option<DeckReading>,
    /// The `.include` and `.lib` lines of the deck the check read, each with
    /// the file it found; absent when the check did not read the buffer as
    /// its own deck.
    includes: Option<Vec<CheckedInclude>>,
    /// The files the open deck's include lines read, as this check read
    /// them, with the deck; absent when the check did not read the deck.
    read_includes: Option<(crate::state::DeckId, Arc<[ReadInclude]>)>,
    /// What the buffer, read as a root deck, says of the program that wrote
    /// it; absent for a dependency.
    dialect_hint: Option<super::dialect::DialectHint>,
    /// The findings as the editor marks them, worked out here so the frame
    /// the check lands in does not read the text for them.
    marks: Arc<[super::diagnostics::ProblemMark]>,
    /// The lines the findings of files the check could not read point at,
    /// by their zero-based line, as it read them.
    missing_file_lines: Arc<[(usize, String)]>,
}

impl CheckedSource {
    /// What a check stopped before it finished leaves: nothing, as what a
    /// stopped check found is never received.
    fn stopped(revision: u64, basis: CheckBasis<'static>) -> Self {
        Self {
            revision,
            basis,
            diagnostics: NetlistDiagnosticCollection::default(),
            symbols: None,
            root_reading: None,
            reading: None,
            includes: None,
            read_includes: None,
            dialect_hint: None,
            marks: Arc::from([]),
            missing_file_lines: Arc::from([]),
        }
    }
}

/// What a check of the shown source reads, taken from the model at one
/// revision. Everything it needs travels with it, so it runs away from the
/// editor's thread.
struct SourceCheck {
    revision: u64,
    basis: CheckBasis<'static>,
    /// The text checked, shared with the editor rather than copied.
    buffer: crate::state::RevisedText,
    deck: CheckedDeck,
    source_path: Option<PathBuf>,
    include_search: rspice_simulation::netlist_preparation::IncludeSearchChain,
    /// Share editor revisions until the worker needs contiguous text.
    editor_sources: Vec<(PathBuf, crate::state::RevisedText)>,
    sealed_sources:
        Option<Result<crate::state::model_library::SealedModelExecutionSources, String>>,
    /// Only a parse of the buffer itself, as its own root, says which of its
    /// lines a run reads. A dependency's sections are selected, and its
    /// conditions decided, by the deck that includes it.
    is_dependency: bool,
    /// For a deck the project keeps as text: the files of the deck, which
    /// the check reads rather than any disk, put together on its worker.
    stored: Option<crate::workbench::documents::deck_files::StoredCheck>,
    /// For a deck the project keeps as text, the model libraries the check
    /// seals, on its worker, when a line of the deck names a file to read.
    sealing: Option<Arc<SealingInputs>>,
    include_resolutions: BTreeMap<String, IncludeResolution>,
    /// The name the page shows the text under: what a source with no file
    /// is read as, and what its findings name.
    shown_path: Option<PathBuf>,
    /// The words the findings the application states itself are put in.
    messages: crate::workbench::MessageCatalog,
    /// The memory of the machine the deck is checked on, read on the frame
    /// as a run reads it: the check holds the deck to the limits a run of
    /// it is held to, sized to that memory.
    machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
    /// For the open deck in front, the deck and the files its include lines
    /// read as the last check of it read them, whose text a file that reads
    /// the same keeps.
    read_before: Option<(crate::state::DeckId, Arc<[ReadInclude]>)>,
}

/// The model libraries a check of a deck the project keeps seals, shared
/// by every check while the catalog stands.
pub(crate) struct SealingInputs {
    catalog: rspice_model_library::ModelCatalog,
}

impl SealingInputs {
    /// What `manager` seals, copied once for each catalog: a stamp names
    /// one content for the life of the process, so the copy held for the
    /// stamps still standing is the catalog as it stands.
    fn of(manager: &crate::state::model_library::ModelLibraryManager) -> Arc<Self> {
        static HELD: std::sync::Mutex<Option<(u64, Arc<SealingInputs>)>> =
            std::sync::Mutex::new(None);
        let catalog = manager.content_stamp();
        let mut held = HELD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((stamps, inputs)) = held.as_ref()
            && *stamps == catalog
        {
            return Arc::clone(inputs);
        }
        let inputs = Arc::new(Self {
            catalog: manager.catalog().clone(),
        });
        *held = Some((catalog, Arc::clone(&inputs)));
        inputs
    }

    /// The libraries sealed, as a run seals them.
    fn seal(&self) -> Result<crate::state::model_library::SealedModelExecutionSources, String> {
        rspice_simulation::model_sources::seal_catalog_execution_sources(&self.catalog)
    }
}

/// The file the Generated netlist's check reads its include lines from:
/// where a run of it reads them. A design not saved yet has none in the
/// browser, and on the desktop one in no folder.
fn generated_check_path(model: &super::Model) -> Option<PathBuf> {
    let design = model.design_file().map(Path::to_path_buf);
    if cfg!(target_arch = "wasm32") {
        return design;
    }
    design.or_else(|| {
        rspice_simulation::netlist_preparation::dependencies::generated_source_owner(None).ok()
    })
}

/// The deck a check parses.
enum CheckedDeck {
    /// The buffer, as its own deck.
    Buffer,
    /// The deck as already composed: `None` when it is the buffer itself.
    Composed(Result<Option<String>, String>),
}

impl CheckedDeck {
    /// The deck as composed: `None` when it is the buffer itself.
    fn compose(self) -> Result<Option<String>, String> {
        match self {
            Self::Buffer => Ok(None),
            Self::Composed(composed) => composed,
        }
    }
}

impl SourceCheck {
    /// The check of the visible source at `revision`, over the model, the
    /// netlist editor's state and where the page's includes resolved, its
    /// findings worded in `messages`.
    fn of(
        model: &super::Model,
        netlist: &super::NetlistDocumentState,
        include_resolutions: &BTreeMap<String, IncludeResolution>,
        revision: u64,
        messages: crate::workbench::MessageCatalog,
    ) -> Self {
        let buffer = model.simulation.source.netlist_content.clone();
        let is_dependency = netlist.front.include().is_some();
        let deck = CheckedDeck::Buffer;
        let source_path = if let Some(dependency) = super::active_dependency_in(model, netlist) {
            dependency.locator().native_origin().map(PathBuf::from)
        } else {
            match netlist.front.root_kind() {
                super::NetlistRoot::Deck => {
                    super::active_deck_file_in(netlist).map(|file| file.path.clone())
                }
                super::NetlistRoot::Generated => generated_check_path(model),
                super::NetlistRoot::Comparison | super::NetlistRoot::RunInput => None,
            }
        };
        let stored = (netlist.front.root_kind() == super::NetlistRoot::Deck)
            .then(|| crate::workbench::documents::deck_files::stored_check(netlist))
            .flatten();
        // The browser build reads included sources from the libraries it
        // sealed, and checks in place: whether the deck names one is read
        // here, where the libraries can be sealed. A deck kept as text reads
        // them beside its own files, on the desktop too, and whether it names
        // one is read on the check's worker, which seals them there.
        let sealing = stored
            .is_some()
            .then(|| SealingInputs::of(&model.model_library_manager));
        let (deck, sealed_sources) = if stored.is_some() {
            (deck, None)
        } else if platform_include_access() == IncludeAccess::AuthenticatedBundleOnly {
            let composed = deck.compose();
            let names_external = match &composed {
                Ok(Some(deck)) => first_external_dependency_line(deck).is_some(),
                Ok(None) => first_external_dependency_line(&buffer).is_some(),
                Err(_) => false,
            };
            let sealed =
                names_external.then(|| model.model_library_manager.seal_execution_sources());
            (CheckedDeck::Composed(composed), sealed)
        } else {
            (deck, None)
        };
        Self {
            revision,
            basis: CheckBasis::of(model, netlist).into_owned(),
            buffer,
            deck,
            source_path,
            include_search: model.include_search_chain(),
            // Every file on disk open on the page, whichever deck it shows
            // with: a deck reads the edits on its tab, not what is on disk.
            editor_sources: netlist
                .front_deck()
                .filter(|deck| !deck.is_stored())
                .into_iter()
                .flat_map(|_| netlist.decks.shared())
                .filter(|held| {
                    matches!(
                        held.key,
                        crate::workbench::documents::open_decks::FileKey::Disk(_)
                    )
                })
                .map(|held| (held.file.path.clone(), held.file.text.clone()))
                .collect(),
            sealed_sources,
            is_dependency,
            stored,
            sealing,
            include_resolutions: include_resolutions.clone(),
            shown_path: super::dialect::shown_source_in(model, netlist)
                .map(|shown| shown.path)
                .filter(|path| !path.as_os_str().is_empty()),
            messages,
            machine: rspice_simulation::execution::run_memory::machine_memory(),
            read_before: netlist
                .front_deck()
                .filter(|_| netlist.front.root_kind() == super::NetlistRoot::Deck && !is_dependency)
                .map(|deck| (deck.id, Arc::clone(&deck.read_includes))),
        }
    }

    /// Check the source; `stop` ends the parse early once the text has moved
    /// on. What it finds is marked as the editor marks it, here rather than
    /// on the frame the check lands in.
    fn run(self, stop: &dyn AbortSignal) -> CheckedSource {
        let buffer = self.buffer.clone();
        let mut checked = self.check(stop);
        if stop.is_aborted() {
            return checked;
        }
        checked.marks =
            super::diagnostics::problem_marks(&checked.diagnostics, &buffer, checked.revision)
                .into();
        checked.missing_file_lines = missing_file_lines(&checked.diagnostics, &buffer);
        checked
    }

    fn check(self, stop: &dyn AbortSignal) -> CheckedSource {
        let Self {
            revision,
            basis,
            buffer,
            deck,
            source_path,
            include_search,
            editor_sources,
            sealed_sources,
            is_dependency,
            stored,
            sealing,
            include_resolutions,
            shown_path,
            messages,
            machine,
            read_before,
        } = self;
        let kept_as_text = stored.is_some();
        let include_search = include_search.with_editor_sources(
            editor_sources
                .into_iter()
                .map(|(path, text)| (path, Arc::from(text.as_str())))
                .collect(),
        );
        // A deck the project keeps as text: its files put together, and the
        // libraries sealed when a line of it names a file to read, here
        // rather than on the frame.
        let stored = stored.map(|stored| stored.sources(&buffer));
        let sealed_sources = sealed_sources.or_else(|| {
            sealing
                .filter(|_| first_external_dependency_line(&buffer).is_some())
                .map(|inputs| inputs.seal())
        });
        // The hint reads the whole text, so it is read here, away from the
        // frame, rather than by the band that shows it.
        let dialect_hint = (!is_dependency)
            .then(|| super::dialect::hint(&buffer))
            .flatten();
        // A check the check of a newer text stopped reads no further: the
        // parse sees it stopped as it reads, and what is left reads the
        // whole text again.
        if stop.is_aborted() {
            return CheckedSource::stopped(revision, basis);
        }
        // A narrow override is parsed as the deck it executes as: the
        // generated base with the override spliced in. Every position the
        // parse reports is a position in that deck, and has to be carried
        // back into the text the editor shows and a fix edits.
        let (composed, unmaterialized) = match deck.compose() {
            Ok(composed) => (composed, None),
            Err(error) => (None, Some(error)),
        };
        let materialized = match (&composed, unmaterialized) {
            (_, Some(error)) => Err(error),
            (Some(deck), None) => Ok(deck.as_str()),
            (None, None) => Ok(buffer.as_str()),
        };
        let in_buffer = |diagnostics: Vec<Diagnostic>| match composed.as_deref() {
            Some(composed) => {
                super::diagnostics::in_authored_text(diagnostics, composed, &buffer, messages)
            }
            None => diagnostics,
        };
        let bound = |mut diagnostics: Vec<Diagnostic>| {
            let validation_id = crate::state::content_digest(&buffer).to_string();
            for diagnostic in &mut diagnostics {
                diagnostic.bind_validation(revision, &validation_id);
            }
            bounded_netlist_diagnostics(diagnostics, &buffer, revision, &validation_id, messages)
        };
        let sealed_sources = match sealed_sources.transpose() {
            Ok(sources) => sources,
            Err(error) => {
                let line = materialized
                    .as_ref()
                    .ok()
                    .and_then(|source| first_external_dependency_line(source));
                let diagnostics = in_buffer(vec![
                    Diagnostic::error(messages.format(
                        MessageId::NetlistImportedIncludesUnreadable,
                        &[("error", &error)],
                    ))
                    .with_line(line),
                ]);
                return CheckedSource {
                    revision,
                    basis,
                    diagnostics: bound(diagnostics),
                    symbols: None,
                    root_reading: None,
                    reading: None,
                    includes: None,
                    read_includes: None,
                    dialect_hint,
                    marks: Arc::from([]),
                    missing_file_lines: Arc::from([]),
                };
            }
        };
        let reads_buffer_as_root = composed.is_none() && !is_dependency;
        let (mut diagnostics, symbols, lines, reading, includes) = if buffer.trim().is_empty() {
            let spectre = rspice_core::netlist::is_spectre_source(
                source_path
                    .as_deref()
                    .or(shown_path.as_deref())
                    .unwrap_or(Path::new("")),
                &buffer,
            );
            (
                Vec::new(),
                Some(Vec::new()),
                Some(rspice_core::netlist::RootReading::default()),
                Some(DeckReading::empty(spectre)),
                Some(CheckedIncludes::default()),
            )
        } else {
            match materialized {
                Ok(source) => {
                    let (diagnostics, symbols, lines, reading, includes) = match &stored {
                        Some((at, files)) => parse_stored(
                            source,
                            at,
                            is_dependency,
                            files,
                            sealed_sources.as_ref(),
                            messages,
                            machine,
                            stop,
                        ),
                        None => parse_buffer_with_context(
                            source,
                            source_path.as_deref(),
                            shown_path.as_deref(),
                            is_dependency,
                            &include_search,
                            platform_include_access(),
                            sealed_sources.as_ref(),
                            basis.definitions.as_deref(),
                            stop,
                            messages,
                            machine,
                        ),
                    };
                    (
                        in_buffer(diagnostics),
                        symbols,
                        lines.filter(|_| reads_buffer_as_root),
                        reading,
                        includes.filter(|_| reads_buffer_as_root),
                    )
                }
                Err(error) => (vec![Diagnostic::error(error)], None, None, None, None),
            }
        };
        if stop.is_aborted() {
            return CheckedSource::stopped(revision, basis);
        }
        // A deck that does not read is read as it says all the same: its
        // dialect may be what is wrong, and stays there to choose.
        let reading = reading.or_else(|| {
            (!is_dependency).then(|| {
                let path = source_path.as_deref().or(shown_path.as_deref());
                let spectre =
                    rspice_core::netlist::is_spectre_source(path.unwrap_or(Path::new("")), &buffer);
                DeckReading::declared(&buffer, spectre)
            })
        });
        // A shadowed include is reported from what this check walked when it
        // read the deck's includes, else from the last run's walk.
        let walked = includes.as_ref().map(|includes| {
            includes
                .lines
                .iter()
                .map(|include| (include.requested.clone(), include.resolution.clone()))
                .collect::<BTreeMap<_, _>>()
        });
        diagnostics.extend(shadowed_include_diagnostics(
            walked.as_ref().unwrap_or(&include_resolutions),
            &buffer,
            messages,
        ));
        super::diagnostics::as_the_reader_sees_them(
            &mut diagnostics,
            &buffer,
            shown_path.as_deref(),
            messages,
        );
        // A successful parse records every include, including open buffers.
        // An empty result clears old readers. A failed check keeps them.
        let read_includes = read_before
            .zip(includes.as_ref())
            .map(|((deck, before), includes)| {
                (
                    deck,
                    read_includes(&includes.sources, &before, kept_as_text),
                )
            });
        CheckedSource {
            revision,
            basis,
            diagnostics: bound(diagnostics),
            symbols,
            root_reading: Some(lines),
            reading,
            includes: includes.map(|includes| includes.lines),
            read_includes,
            dialect_hint,
            marks: Arc::from([]),
            missing_file_lines: Arc::from([]),
        }
    }
}

fn bounded_netlist_diagnostics(
    diagnostics: Vec<Diagnostic>,
    buffer: &str,
    revision: u64,
    validation_id: &str,
    messages: MessageCatalog,
) -> NetlistDiagnosticCollection {
    NetlistDiagnosticCollection::try_new(diagnostics, buffer).unwrap_or_else(|error| {
        let mut diagnostic = Diagnostic::current(
            "rspice.diagnostics",
            "DIAGNOSTIC-CAPACITY",
            DiagnosticSeverity::Error,
            messages.text(MessageId::NetlistTooManyFindings),
        );
        diagnostic.details = error;
        diagnostic.bind_validation(revision, validation_id);
        NetlistDiagnosticCollection::try_new(vec![diagnostic], buffer).unwrap_or_default()
    })
}

/// Parse an in-memory source that owns no external dependency path.
///
/// Tests and dependency-free callers retain this convenience entry point;
/// the live editor uses [`parse_buffer_with_context`] so include resolution
/// receives the exact active-document origin used by execution.
#[cfg(test)]
fn parse_buffer(buffer: &str) -> (Vec<Diagnostic>, Option<Vec<completion::SymbolEntry>>) {
    let (diagnostics, symbols, _, _, _) = parse_buffer_with_context(
        buffer,
        None,
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        platform_include_access(),
        None,
        None,
        &rspice_core::abort_signal::NoAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );
    (diagnostics, symbols)
}

/// One parse of the visible source: its findings, the symbols it defines,
/// what the parse made of the lines of the source itself, and how the engine
/// read it. The last three are absent when the parse did not complete.
type BufferParse = (
    Vec<Diagnostic>,
    Option<Vec<completion::SymbolEntry>>,
    Option<rspice_core::netlist::RootReading>,
    Option<DeckReading>,
    Option<CheckedIncludes>,
);

/// The `.include` and `.lib` lines a parse read, and the files they read.
#[derive(Default)]
struct CheckedIncludes {
    /// Each line, with the file it found.
    lines: Vec<CheckedInclude>,
    /// Each file the lines read, once.
    sources: Vec<IncludedSource>,
}

/// A file a parse's include lines read, once, as it read it.
struct IncludedSource {
    /// Where the parse found it.
    path: PathBuf,
    /// The lines that read it, the first first, as [`ReadInclude`] keeps
    /// them.
    read_at: Vec<IncludeLine>,
    /// The inline sections the `.lib` lines that read it select.
    sections: Vec<String>,
    /// All of it.
    text: Arc<str>,
}

/// The files `sources` names, each as the lines that read it read it, with
/// its length and time on disk: a file that reads as one of `before` does
/// keeps its text, and `before` stands when every file does and none moved
/// on disk. A deck `kept_as_text` names its files by their path from the
/// deck, and none is on disk.
fn read_includes(
    sources: &[IncludedSource],
    before: &Arc<[ReadInclude]>,
    kept_as_text: bool,
) -> Arc<[ReadInclude]> {
    let named = |path: &Path| {
        if kept_as_text {
            PathBuf::from(rspice_design::deck::stored_file_path(path))
        } else {
            path.to_path_buf()
        }
    };
    let read = sources
        .iter()
        .filter_map(|source| {
            let path = named(&source.path);
            let selected = source
                .sections
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let (text, _) =
                rspice_core::netlist::read_library_sections(&source.text, &selected).ok()?;
            let seen = (!kept_as_text)
                .then(|| crate::workbench::documents::deck_files::read_seen(&path))
                .flatten();
            let text = before
                .iter()
                .find(|read| read.path == path && read.text == *text)
                .map_or_else(
                    || crate::state::RevisedText::new(text.into_owned()),
                    |kept| kept.text.clone(),
                );
            Some(ReadInclude {
                path,
                text,
                seen,
                read_at: source
                    .read_at
                    .iter()
                    .map(|at| IncludeLine {
                        file: named(&at.file),
                        ..at.clone()
                    })
                    .collect(),
            })
        })
        .collect::<Vec<_>>();
    let unchanged = read.len() == before.len()
        && read.iter().zip(before.iter()).all(|(now, then)| {
            now.path == then.path
                && now.text.revision() == then.text.revision()
                && now.seen == then.seen
                && now.read_at == then.read_at
        });
    if unchanged {
        Arc::clone(before)
    } else {
        read.into()
    }
}

/// The `.include` and `.lib` lines a parse read, each with the file it
/// found, and for a `.lib` line that selects a section, the sections that
/// file declares: a library two lines name is read for them once. Then each
/// file they read, once, with the sections its lines select.
fn checked_includes(netlist: &rspice_core::Netlist) -> CheckedIncludes {
    let mut sources = Vec::<IncludedSource>::new();
    for edge in netlist.resolved_includes() {
        let at = match sources
            .iter()
            .position(|source| source.path == edge.resolved_path())
        {
            Some(at) => at,
            None => {
                sources.push(IncludedSource {
                    path: edge.resolved_path().to_path_buf(),
                    read_at: Vec::new(),
                    sections: Vec::new(),
                    text: Arc::from(edge.source()),
                });
                sources.len() - 1
            }
        };
        let written = edge.requested_path().trim_matches(['"', '\'']);
        let lines = &mut sources[at].read_at;
        if !lines
            .iter()
            .any(|line| line.file == edge.owner_path() && line.written == written)
        {
            lines.push(IncludeLine {
                file: edge.owner_path().to_path_buf(),
                line: edge.directive_line(),
                written: written.to_owned(),
            });
        }
        let selected = &mut sources[at].sections;
        if let Some(section) = edge.selected_section()
            && !selected
                .iter()
                .any(|kept| kept.eq_ignore_ascii_case(section))
        {
            selected.push(section.to_owned());
        }
    }
    let mut sections: BTreeMap<PathBuf, Arc<[rspice_core::library::LibSectionSummary]>> =
        BTreeMap::new();
    let lines = netlist
        .resolved_includes()
        .iter()
        .map(|edge| {
            let declared = if edge.selected_section().is_some() {
                sections
                    .entry(edge.resolved_path().to_path_buf())
                    .or_insert_with(|| {
                        rspice_core::library::enumerate_lib_sections(edge.source().as_bytes())
                            .into()
                    })
                    .clone()
            } else {
                Arc::from([])
            };
            CheckedInclude {
                owner: edge.owner_path().to_path_buf(),
                line: edge.directive_line(),
                requested: edge.requested_path().to_owned(),
                path: edge.resolved_path().to_path_buf(),
                section: edge.selected_section().map(str::to_owned),
                resolution: edge.resolution().clone(),
                sections: declared,
            }
        })
        .collect();
    CheckedIncludes { lines, sources }
}

/// Check `buffer`, the text of the file `source_path`, or of no file and
/// called `name`, as the engine reads it under that name: SPICE, or Spectre
/// for a `.scs` name or a `simulator lang=` line; within the limits a run of
/// it on `machine` is held to. A run of it is `given` what that lookup
/// finds beyond its own lines. An `include` is read as a deck includes it:
/// its first line is a card, where a deck's first line is its title.
#[allow(clippy::too_many_arguments)]
fn parse_buffer_with_context(
    buffer: &str,
    source_path: Option<&Path>,
    name: Option<&Path>,
    include: bool,
    include_search: &rspice_simulation::netlist_preparation::IncludeSearchChain,
    include_access: IncludeAccess,
    sealed_sources: Option<&crate::state::model_library::SealedModelExecutionSources>,
    given: Option<&ModelLookup>,
    abort: &dyn AbortSignal,
    messages: MessageCatalog,
    machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
) -> BufferParse {
    let external_line = first_external_dependency_line(buffer);
    let file = match source_path
        .map(|path| editor_parse_source(path, messages))
        .transpose()
    {
        Ok(file) => file,
        Err(error) => return (vec![Diagnostic::error(error)], None, None, None, None),
    };
    let spectre = rspice_core::netlist::is_spectre_source(
        file.as_deref().or(name).unwrap_or(Path::new("")),
        buffer,
    );
    let options = rspice_core::netlist::NetlistParseOptions {
        resource_limits: rspice_simulation::execution::run_memory::deck_limits(machine),
        read_as_include: include,
        read_past_refused_cards: true,
        ..Default::default()
    };
    // The name the parse reads the text under, which its findings name, and
    // the parse.
    let (parse_source, parsed) = match (file, external_line) {
        (None, Some(line)) => {
            return (
                vec![
                    Diagnostic::error(messages.text(MessageId::NetlistDeckHasNoFolder))
                        .with_line(Some(line)),
                ],
                None,
                None,
                None,
                None,
            );
        }
        (file, None) if !spectre => (
            file.or_else(|| name.map(Path::to_path_buf)),
            // A dependency-free deck needs no ambient filesystem or
            // browser-file capability. Parsing it in-memory is both
            // sufficient and prevents the authenticated-bundle policy from
            // rejecting ordinary owned source merely because the target is
            // WASM.
            rspice_core::Netlist::parse_with_options_and_abort(buffer, options, abort),
        ),
        (Some(file), _) if include_access == IncludeAccess::NativeFilesystem => {
            // One owner decides which engine entry point a host-file parse
            // goes through, so the editor lints the deck against exactly the
            // chain a run would seal it against.
            let parsed = include_search.parse_with_abort(buffer, Some(&file), options, abort);
            (Some(file), parsed)
        }
        (file, None) => {
            // Only a parse under a name reaches the Spectre front end. A
            // Spectre deck with no file to read includes from, or in the
            // browser, is read alone, under its own name.
            let root = spectre_root(file.as_deref().or(name));
            let bundle = match rspice_core::netlist::SealedSourceBundle::try_new([(
                root.clone(),
                buffer.to_owned(),
            )]) {
                Ok(bundle) => bundle,
                Err(error) => {
                    return (
                        parse_error_diagnostics_at(&error, None, messages),
                        None,
                        None,
                        None,
                        None,
                    );
                }
            };
            let parsed =
                rspice_core::Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
                    buffer, &root, bundle, options, abort,
                );
            (Some(root), parsed)
        }
        (Some(file), Some(_)) => {
            let Some(sealed_sources) = sealed_sources else {
                return (
                    vec![
                        Diagnostic::error(messages.text(MessageId::NetlistBrowserIncludesImported))
                            .with_line(external_line),
                    ],
                    None,
                    None,
                    None,
                    None,
                );
            };
            let bundle = match sealed_sources.bundle_for_root(&file, buffer) {
                Ok(bundle) => bundle,
                Err(error) => {
                    return (
                        vec![Diagnostic::error(error).with_line(external_line)],
                        None,
                        None,
                        None,
                        None,
                    );
                }
            };
            let parsed =
                rspice_core::Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
                    buffer, &file, bundle, options, abort,
                );
            (Some(file), parsed)
        }
    };
    parse_findings(
        parsed,
        parse_source.as_deref(),
        buffer,
        spectre,
        source_path,
        given,
        messages,
        machine,
    )
}

/// Check `buffer`, the file of a deck the project keeps as text that the
/// engine reads at `at`, among `files`, every file of the deck where the
/// engine reads it, and beside the model sources sealed for it; within the
/// limits a run of it on `machine` is held to. An `include` is read as the
/// deck includes it, from its first line.
#[allow(clippy::too_many_arguments)]
fn parse_stored(
    buffer: &str,
    at: &Path,
    include: bool,
    files: &[(PathBuf, String)],
    sealed_sources: Option<&crate::state::model_library::SealedModelExecutionSources>,
    messages: MessageCatalog,
    machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
    abort: &dyn AbortSignal,
) -> BufferParse {
    let spectre = rspice_core::netlist::is_spectre_source(at, buffer);
    let bundle = match sealed_sources {
        Some(sealed) => sealed.relative_bundle_with(files.to_vec()),
        None => rspice_core::netlist::SealedSourceBundle::try_new_relative(files.iter().cloned())
            .map_err(|error| error.to_string()),
    };
    let bundle = match bundle {
        Ok(bundle) => bundle,
        Err(error) => return (vec![Diagnostic::error(error)], None, None, None, None),
    };
    let options = rspice_core::netlist::NetlistParseOptions {
        resource_limits: rspice_simulation::execution::run_memory::deck_limits(machine),
        read_as_include: include,
        read_past_refused_cards: true,
        ..Default::default()
    };
    let parsed = rspice_core::Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
        buffer, at, bundle, options, abort,
    );
    let missing = match &parsed {
        Err(rspice_core::netlist::ParseWithAbortError::Parse(
            rspice_core::netlist::ParseError::MissingSources(missing),
        )) => missing.iter().filter_map(not_in_deck).collect(),
        Err(rspice_core::netlist::ParseWithAbortError::Parse(missing)) => {
            not_in_deck(missing).into_iter().collect()
        }
        Ok(_) | Err(rspice_core::netlist::ParseWithAbortError::Aborted) => Vec::new(),
    };
    let mut found = parse_findings(
        parsed,
        Some(at),
        buffer,
        spectre,
        None,
        None,
        messages,
        machine,
    );
    // Each line that names a file the deck does not keep says so in the
    // reader's words, and offers to add it.
    for (origin, requested, outside) in missing {
        let Some(diagnostic) = found.0.iter_mut().find(|diagnostic| {
            diagnostic.fix.is_none()
                && diagnostic.source_path == origin.path
                && diagnostic.source_line == origin.line.checked_sub(1)
        }) else {
            continue;
        };
        let id = if outside {
            MessageId::NetlistFileOutsideDeck
        } else {
            MessageId::NetlistFileNotInDeck
        };
        diagnostic.message = messages.format(id, &[("path", &requested)]);
        diagnostic.fix = add_file_fix(files, &origin, &requested, outside, messages);
        diagnostic.refresh_canonical_location();
    }
    found
}

/// Where a file a deck kept as text names and does not keep is named, the
/// name, and whether it is outside the deck, when `error` says so.
fn not_in_deck(
    error: &rspice_core::netlist::ParseError,
) -> Option<(rspice_core::netlist::NetlistSourceLocation, String, bool)> {
    match error {
        rspice_core::netlist::ParseError::SourceNotInDeck {
            origin: Some(origin),
            requested,
            outside,
        } => Some((origin.clone(), requested.clone(), *outside)),
        _ => None,
    }
}

/// Add file…, for the line at `origin` of a deck kept as text that names
/// `requested`, a file the deck does not keep, `outside` it by an absolute
/// path: the picked file is kept where the line reads it, or beside the
/// file the line is in by its name, and the line then names it so.
fn add_file_fix(
    files: &[(PathBuf, String)],
    origin: &rspice_core::netlist::NetlistSourceLocation,
    requested: &str,
    outside: bool,
    messages: crate::workbench::MessageCatalog,
) -> Option<crate::state::netlist_diagnostics::DiagnosticFix> {
    let owner = rspice_design::deck::stored_file_path(origin.path.as_deref()?);
    let line = origin.line.checked_sub(1)?;
    let text = files
        .iter()
        .find(|(identity, _)| rspice_design::deck::stored_file_path(identity) == owner)
        .map(|(_, text)| text.as_str())?;
    let span = crate::workbench::documents::deck_files::named_path_span(text, line, requested)?;
    let keep_as = crate::workbench::documents::deck_files::kept_path(&owner, requested, outside);
    let rewrite_to = outside.then(|| {
        keep_as
            .rsplit('/')
            .next()
            .unwrap_or(keep_as.as_str())
            .to_owned()
    });
    Some(crate::state::netlist_diagnostics::DiagnosticFix {
        label: messages.text(MessageId::NetlistAddFileToDeck),
        replacement: rewrite_to
            .clone()
            .unwrap_or_else(|| text[span.clone()].to_owned()),
        span,
        add_file: Some(crate::state::netlist_diagnostics::DeckFileRequest {
            owner,
            line,
            requested: requested.to_owned(),
            keep_as,
            rewrite_to,
        }),
    })
}

/// What one parse of `buffer`, read under the name `parse_source`, found:
/// its findings, symbols, line readings, reading and includes. A run of it is
/// `given` what that lookup finds beyond its own lines.
#[allow(clippy::too_many_arguments)]
fn parse_findings(
    parsed: Result<rspice_core::Netlist, rspice_core::netlist::ParseWithAbortError>,
    parse_source: Option<&Path>,
    buffer: &str,
    spectre: bool,
    source_path: Option<&Path>,
    given: Option<&ModelLookup>,
    messages: MessageCatalog,
    machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
) -> BufferParse {
    // A deck past a limit sized to the machine it is checked on is too big
    // for that machine, which the finding says as a refusal to run it does.
    let sized = match &parsed {
        Err(rspice_core::netlist::ParseWithAbortError::Parse(
            rspice_core::netlist::ParseError::ResourceLimit(refusal),
        )) => rspice_simulation::execution::run_memory::sized_refusal(refusal, machine),
        _ => None,
    };
    if let Some(words) = sized {
        return (vec![Diagnostic::error(words)], None, None, None, None);
    }
    match parsed {
        Ok(netlist) if !netlist.refused_cards.is_empty() => {
            let reading = DeckReading::of(&netlist, buffer, spectre);
            (
                refused_card_findings(&netlist, parse_source, buffer, reading, given, messages),
                None,
                None,
                Some(reading),
                None,
            )
        }
        Ok(netlist) => {
            let mut lines = netlist.root_reading();
            // A name in a branch no instance takes is asked for by nothing,
            // whether the subcircuit has instances or none.
            let mut unread = lines.unused.clone();
            unread.append(&mut lines.without_instance);
            let mut diagnostics = parser_diagnostics(&netlist, buffer, parse_source, messages);
            if let Err(error) = rspice_core::netlist::validate_output_requests(&netlist) {
                diagnostics.extend(parse_error_diagnostics_at(&error, parse_source, messages));
            }
            diagnostics.extend(connection_count_findings(&netlist, parse_source));
            diagnostics.extend(unknown_name_findings(
                buffer,
                root_kind(parse_source, buffer),
                &netlist,
                &unread,
                given,
                messages,
            ));
            (
                diagnostics,
                Some(harvest_symbols(&netlist, messages)),
                Some(lines),
                Some(DeckReading::of(&netlist, buffer, spectre)),
                Some(checked_includes(&netlist)),
            )
        }
        Err(rspice_core::netlist::ParseWithAbortError::Parse(error)) => (
            parse_error_diagnostics_at(&error, parse_source, messages),
            None,
            None,
            None,
            None,
        ),
        Err(rspice_core::netlist::ParseWithAbortError::Aborted) => (
            vec![
                Diagnostic::current(
                    "rspice.netlist.parser",
                    "SPICE-VALIDATION-CANCELLED",
                    DiagnosticSeverity::Info,
                    messages.text(MessageId::NetlistCheckStopped),
                )
                .with_source_path(source_path.map(Path::to_path_buf)),
            ],
            None,
            None,
            None,
            None,
        ),
    }
}

/// How the engine reads `buffer`, a deck read under the name `path`.
fn root_kind(path: Option<&Path>, buffer: &str) -> rspice_core::netlist::SourceKind {
    rspice_core::netlist::SourceKind::of(path.unwrap_or(Path::new("")), buffer, true)
}

/// The findings of `buffer`, read as `netlist` without the cards that do not
/// read: each of those cards, with the dialect that reads it where another
/// than the deck's `reading` does, and what the others get wrong whatever the
/// missing ones say. The engine's warnings can follow from a missing card,
/// so they wait until every card reads.
fn refused_card_findings(
    netlist: &rspice_core::Netlist,
    parse_source: Option<&Path>,
    buffer: &str,
    reading: DeckReading,
    given: Option<&ModelLookup>,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    let mut diagnostics = netlist
        .refused_cards
        .iter()
        .flat_map(|card| {
            let mut findings =
                refused_card_diagnostics(card, parse_source, messages).collect::<Vec<_>>();
            let here = card.origin.path.is_none() || card.origin.path == netlist.source_path;
            if here
                && let Some(read_as) = reading.dialect()
                && let Some(finding) = findings.first_mut()
                && let Some(other) =
                    super::dialect::other_that_reads(buffer, card.origin.line, read_as)
            {
                finding.message = messages.format(
                    MessageId::NetlistOtherDialectReadsLine,
                    &[
                        ("finding", finding.message.trim_end_matches('.')),
                        (
                            "program",
                            &messages.text(super::dialect::program_name(other)),
                        ),
                    ],
                );
                finding.refresh_canonical_location();
            }
            findings
        })
        .collect::<Vec<_>>();
    diagnostics.extend(connection_count_findings(netlist, parse_source));
    // A card refused in an included file may define a name used here.
    let all_here = netlist
        .refused_cards
        .iter()
        .all(|card| card.origin.path.is_none() || card.origin.path == netlist.source_path);
    if all_here {
        let mut lines = netlist.root_reading();
        lines.unused.append(&mut lines.without_instance);
        diagnostics.extend(unknown_name_findings(
            buffer,
            root_kind(parse_source, buffer),
            netlist,
            &lines.unused,
            given,
            messages,
        ));
    }
    diagnostics
}

/// One finding at each instance whose nodes are not as many as its
/// subcircuit has ports, which a run refuses.
fn connection_count_findings(
    netlist: &rspice_core::Netlist,
    parse_source: Option<&Path>,
) -> impl Iterator<Item = Diagnostic> {
    netlist
        .connection_count_refusals()
        .into_iter()
        .map(move |(origin, refusal)| {
            Diagnostic::error(refusal).with_source_location(&origin, parse_source)
        })
}

/// The absolute name a deck that is no file on disk is read under: its own
/// name under the root folder, or `netlist` there when it has none.
fn spectre_root(name: Option<&Path>) -> PathBuf {
    let name = name.unwrap_or(Path::new("netlist"));
    if name.has_root() {
        name.to_path_buf()
    } else {
        Path::new("/").join(name)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn editor_parse_source(path: &Path, messages: MessageCatalog) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }
    let current = std::env::current_dir().map_err(|error| {
        messages.format(
            MessageId::NetlistDeckFolderUnknown,
            &[("error", &error.to_string())],
        )
    })?;
    let absolute = current.join(path);
    Ok(absolute.canonicalize().unwrap_or(absolute))
}

#[cfg(target_arch = "wasm32")]
fn editor_parse_source(path: &Path, _messages: MessageCatalog) -> Result<PathBuf, String> {
    Ok(path.to_path_buf())
}

/// One warning per include whose relative name names a second file later in
/// the search chain.
///
/// The chain was walked by the engine when the closure was resolved; nothing
/// here re-walks it, so the Problems row, the navigator row and the deck that
/// actually ran cannot disagree about which file won.
fn shadowed_include_diagnostics(
    include_resolutions: &BTreeMap<String, IncludeResolution>,
    buffer: &str,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    if include_resolutions.is_empty() {
        return Vec::new();
    }
    buffer
        .lines()
        .enumerate()
        .filter_map(|(line, raw)| {
            let requested = rspice_core::netlist::parse_include_directive(raw).or_else(|| {
                rspice_core::netlist::parse_lib_directive(raw)
                    .and_then(|(path, section)| section.is_some().then_some(path))
            })?;
            let resolution = include_resolutions.get(&requested)?;
            let shadowed = resolution.shadowed().next()?;
            Some(
                Diagnostic::current(
                    "rspice.netlist.include",
                    "SPICE-INCLUDE-SHADOWED",
                    DiagnosticSeverity::Warning,
                    messages.format(
                        MessageId::NetlistIncludeShadows,
                        &[
                            ("name", &requested),
                            (
                                "found",
                                &crate::workbench::documents::deck_files::path_text(
                                    resolution.resolved(),
                                ),
                            ),
                            ("hidden", &shadowed.path().display().to_string()),
                        ],
                    ),
                )
                .with_line(Some(line)),
            )
        })
        .collect()
}

fn first_external_dependency_line(buffer: &str) -> Option<usize> {
    buffer.lines().enumerate().find_map(|(line, raw)| {
        let include = rspice_core::netlist::parse_include_directive(raw).is_some();
        let external_lib = rspice_core::netlist::parse_lib_directive(raw)
            .is_some_and(|(_, section)| section.is_some());
        (include || external_lib).then_some(line)
    })
}

/// Convert a typed parse failure into editor diagnostics. Aggregate semantic
/// failures remain one row per authored card so distinct source origins are
/// localized without flooding the strip; ordered and repeated occurrences are
/// retained inside that card's message.
#[cfg(test)]
fn parse_error_diagnostics(error: rspice_core::netlist::ParseError) -> Vec<Diagnostic> {
    parse_error_diagnostics_at(
        &error,
        None,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
}

/// The findings of a card that does not read, each at the place its refusal
/// names, or at the card.
fn refused_card_diagnostics(
    card: &rspice_core::netlist::RefusedCard,
    editor_source_path: Option<&Path>,
    messages: MessageCatalog,
) -> impl Iterator<Item = Diagnostic> {
    parse_error_diagnostics_at(&card.error, editor_source_path, messages)
        .into_iter()
        .map(move |diagnostic| match diagnostic.source_line {
            Some(_) => diagnostic,
            None => diagnostic.with_source_location(&card.origin, editor_source_path),
        })
}

fn parse_error_diagnostics_at(
    error: &rspice_core::netlist::ParseError,
    editor_source_path: Option<&Path>,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    // Every file the deck names that could not be read is a finding at the
    // line that names it.
    if let rspice_core::netlist::ParseError::MissingSources(missing) = error {
        return missing
            .iter()
            .flat_map(|missing| parse_error_diagnostics_at(missing, editor_source_path, messages))
            .collect();
    }
    if let rspice_core::netlist::ParseError::RefusedCards(cards) = error {
        return cards
            .iter()
            .flat_map(|card| refused_card_diagnostics(card, editor_source_path, messages))
            .collect();
    }
    let rspice_core::netlist::ParseError::OutputSymbolValidation(validation) = error else {
        return vec![parse_error_diagnostic_at(
            error,
            editor_source_path,
            messages,
        )];
    };

    let mut groups = Vec::<(
        rspice_core::netlist::OutputDirectiveKind,
        rspice_core::netlist::NetlistSourceLocation,
        Vec<String>,
    )>::new();
    for unresolved in &validation.unresolved {
        let entry = messages.format(
            MessageId::NetlistUndefinedOutput,
            &[
                ("kind", &unresolved.kind.to_string()),
                ("symbol", &unresolved.symbol.to_string()),
                ("operator", &unresolved.operator.to_string()),
            ],
        );
        match groups.last_mut() {
            Some((directive, origin, entries))
                if *directive == unresolved.directive && *origin == unresolved.origin =>
            {
                entries.push(entry);
            }
            _ => groups.push((unresolved.directive, unresolved.origin.clone(), vec![entry])),
        }
    }

    groups
        .into_iter()
        .map(|(directive, origin, entries)| {
            Diagnostic::error(messages.format(
                MessageId::NetlistUndefinedOutputs,
                &[
                    ("directive", &directive.to_string()),
                    ("place", &origin.to_string()),
                    ("names", &entries.join(", ")),
                ],
            ))
            .with_source_location(&origin, editor_source_path)
        })
        .collect()
}

/// The code of a finding at a line that names a file nothing holds.
const NOT_FOUND: &str = "SPICE-INCLUDE-NOT-FOUND";
/// The code of a finding at a line of a deck kept as text that names a file
/// the deck does not keep.
const MISSING_FROM_DECK: &str = "SPICE-INCLUDE-NOT-IN-DECK";

/// Whether `diagnostic` says the line it is at names a file the check could
/// not read, so the outline can mark that include as missing.
pub(crate) fn is_missing_file_finding(diagnostic: &Diagnostic) -> bool {
    matches!(&*diagnostic.canonical.code, NOT_FOUND | MISSING_FROM_DECK)
}

/// The lines of `buffer` that `diagnostics`' findings of files a check could
/// not read point at, by their zero-based line, read in one pass.
fn missing_file_lines(
    diagnostics: &NetlistDiagnosticCollection,
    buffer: &crate::state::RevisedText,
) -> Arc<[(usize, String)]> {
    let wanted = diagnostics
        .iter()
        .filter(|finding| is_missing_file_finding(finding))
        .filter_map(|finding| finding.line)
        .collect::<std::collections::BTreeSet<_>>();
    let Some(&last) = wanted.last() else {
        return Arc::from([]);
    };
    buffer
        .lines()
        .enumerate()
        .take(last + 1)
        .filter(|(line, _)| wanted.contains(line))
        .map(|(line, text)| (line, text.to_owned()))
        .collect()
}

/// The finding at `origin`, the line that names a file the check could not
/// read, or at the top of the deck when no line is known.
fn missing_file_finding(
    code: &str,
    message: String,
    origin: Option<rspice_core::netlist::NetlistSourceLocation>,
    editor_source_path: Option<&Path>,
) -> Diagnostic {
    let origin = origin.unwrap_or_else(|| match editor_source_path {
        Some(path) => rspice_core::netlist::NetlistSourceLocation::in_file(path, 0),
        None => rspice_core::netlist::NetlistSourceLocation::in_memory(0),
    });
    Diagnostic::current(
        "rspice.netlist.parser",
        code,
        DiagnosticSeverity::Error,
        message,
    )
    .with_source_location(&origin, editor_source_path)
}

#[cfg(test)]
fn parse_error_diagnostic(error: rspice_core::netlist::ParseError) -> Diagnostic {
    parse_error_diagnostic_at(
        &error,
        None,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
}

fn parse_error_diagnostic_at(
    error: &rspice_core::netlist::ParseError,
    editor_source_path: Option<&Path>,
    messages: MessageCatalog,
) -> Diagnostic {
    use rspice_core::netlist::ParseError;

    match error {
        ParseError::Syntax { line, message } => {
            // Parser lines are 1-based; `line == 0` means "unlocated".
            let (message, origin) =
                mapped_syntax_origin(message.clone(), *line, editor_source_path);
            Diagnostic::error(message).with_source_location(&origin, editor_source_path)
        }
        // The check of a deck kept as text words it from the catalogue.
        ParseError::SourceNotInDeck {
            origin,
            requested,
            outside,
        } => {
            let message = ParseError::SourceNotInDeck {
                origin: None,
                requested: requested.clone(),
                outside: *outside,
            }
            .to_string();
            missing_file_finding(
                MISSING_FROM_DECK,
                message,
                origin.clone(),
                editor_source_path,
            )
        }
        ParseError::SourceNotFound {
            origin,
            requested,
            looked_in,
        } => {
            let message = ParseError::SourceNotFound {
                origin: None,
                requested: requested.clone(),
                looked_in: looked_in.clone(),
            }
            .to_string();
            let origin = origin
                .clone()
                .map(|origin| rspice_core::netlist::NetlistSourceLocation {
                    path: origin.path.map(canonical_diagnostic_source),
                    line: origin.line,
                });
            missing_file_finding(NOT_FOUND, message, origin, editor_source_path)
        }
        ParseError::MissingSubcircuitEnds(error) => Diagnostic::error(error.to_string())
            .with_source_location(&error.opened_at, editor_source_path),
        ParseError::DuplicateSubcircuitPortBinding(error) => {
            let detail = messages.format(
                MessageId::NetlistDuplicatePortDetail,
                &[
                    ("subcircuit", &error.subcircuit_name.to_string()),
                    (
                        "subcircuit_read",
                        &error.canonical_subcircuit_name.to_string(),
                    ),
                    ("instance", &error.qualified_instance_name.to_string()),
                    ("formal", &error.formal_port.to_string()),
                    ("first", &error.first_position.to_string()),
                    ("second", &error.conflicting_position.to_string()),
                    ("first_node", &error.first_actual_node.to_string()),
                    ("second_node", &error.conflicting_actual_node.to_string()),
                ],
            );
            Diagnostic::error(format!("{error}\n{detail}"))
        }
        ParseError::GlobalSubcircuitPortBinding(error) => {
            let detail = messages.format(
                MessageId::NetlistGlobalPortDetail,
                &[
                    ("subcircuit", &error.subcircuit_name.to_string()),
                    (
                        "subcircuit_read",
                        &error.canonical_subcircuit_name.to_string(),
                    ),
                    ("instance", &error.qualified_instance_name.to_string()),
                    ("formal", &error.formal_port.to_string()),
                    ("position", &error.position.to_string()),
                    ("node", &error.actual_node.to_string()),
                ],
            );
            Diagnostic::error(format!("{error}\n{detail}"))
        }
        ParseError::UndefinedSubcircuit(error) => {
            let detail = messages.format(
                MessageId::NetlistUndefinedSubcircuitDetail,
                &[
                    ("subcircuit", &error.subcircuit_name.to_string()),
                    (
                        "subcircuit_read",
                        &error.canonical_subcircuit_name.to_string(),
                    ),
                    ("instance", &error.qualified_instance_name.to_string()),
                    ("instance_read", &error.canonical_instance_name.to_string()),
                ],
            );
            Diagnostic::error(format!("{error}\n{detail}"))
        }
        ParseError::MissingDeviceModel(error) => {
            let detail = messages.format(
                MessageId::NetlistMissingModelDetail,
                &[
                    ("device", &error.device_name.to_string()),
                    ("device_read", &error.canonical_device_name.to_string()),
                    ("kind", &error.device_type.to_string()),
                ],
            );
            Diagnostic::error(format!("{error}\n{detail}"))
        }
        ParseError::UndefinedMutualInductorReference(error) => {
            let scope = error
                .scope_name
                .clone()
                .unwrap_or_else(|| messages.text(MessageId::NetlistTopLevel));
            let detail = messages.format(
                MessageId::NetlistCouplingDetail,
                &[
                    ("coupling", &error.qualified_coupling_name.to_string()),
                    ("coupling_read", &error.canonical_coupling_name.to_string()),
                    ("inductor", &error.qualified_inductor_name.to_string()),
                    ("inductor_read", &error.canonical_inductor_name.to_string()),
                    ("scope", &scope),
                    ("position", &error.reference_position.to_string()),
                ],
            );
            Diagnostic::error(format!("{error}\n{detail}"))
                .with_source_location(&error.origin, editor_source_path)
        }
        ParseError::OutputSymbolValidation(error) => Diagnostic::error(error.to_string()),
        ParseError::OutputExpressionValidation(error) => Diagnostic::error(format!(
            "{error}\n{}",
            messages.format(
                MessageId::NetlistExpressionDetail,
                &[
                    ("directive", &error.directive.to_string()),
                    ("expression", &format!("{{{}}}", error.expression)),
                ],
            )
        ))
        .with_source_location(&error.origin, editor_source_path),
        ParseError::StartupDirectiveConflict(error) => Diagnostic::error(format!(
            "{error}\n{}",
            messages.format(
                MessageId::NetlistStartupConflictDetail,
                &[
                    ("first", error.first_kind.as_spice_directive()),
                    ("first_place", &error.first.to_string()),
                    ("second", error.conflicting_kind.as_spice_directive()),
                    ("second_place", &error.conflicting.to_string()),
                ],
            )
        ))
        .with_source_location(&error.conflicting, editor_source_path),
        ParseError::DeviceInitialCondition(error) => {
            let origin = device_initial_condition_diagnostic_origin(error);
            Diagnostic::error(error.to_string()).with_source_location(origin, editor_source_path)
        }
        ParseError::ResourceLimit(refusal) => Diagnostic::error(messages.resource_refusal(refusal)),
        ParseError::AtCard(at) => {
            Diagnostic::error(at.words()).with_source_location(&at.place.card, editor_source_path)
        }
        other => Diagnostic::error(other.to_string()),
    }
}

fn mapped_syntax_origin(
    message: String,
    line: usize,
    editor_source_path: Option<&Path>,
) -> (String, rspice_core::netlist::NetlistSourceLocation) {
    if line > 0 {
        let marker = format!(":{line}: ");
        // Source-mapped core errors use `<path>:<line>: <detail>`. Search from
        // the right so Windows drive prefixes (`C:` and `\\?\C:`) and any
        // earlier colon-bearing path component remain part of the path.
        if let Some(marker_start) = message.rfind(&marker)
            && marker_start > 0
        {
            let source = canonical_diagnostic_source(PathBuf::from(&message[..marker_start]));
            let detail = message[marker_start + marker.len()..].to_owned();
            return (
                detail,
                rspice_core::netlist::NetlistSourceLocation::in_file(source, line),
            );
        }
    }
    let origin = match editor_source_path {
        Some(path) => rspice_core::netlist::NetlistSourceLocation::in_file(path, line),
        None => rspice_core::netlist::NetlistSourceLocation::in_memory(line),
    };
    (message, origin)
}

/// A source-mapped error shows an included file without the Windows verbatim
/// `\\?\` prefix; every other diagnostic names the file by its canonical path.
fn canonical_diagnostic_source(path: PathBuf) -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if path.is_absolute() {
        return path.canonicalize().unwrap_or(path);
    }
    path
}

fn device_initial_condition_diagnostic_origin(
    error: &rspice_core::netlist::DeviceInitialConditionError,
) -> &rspice_core::netlist::NetlistSourceLocation {
    use rspice_core::netlist::DeviceInitialConditionError;

    match error {
        DeviceInitialConditionError::DuplicateDirective { duplicate, .. } => duplicate,
        DeviceInitialConditionError::MalformedSource { record_origin, .. } => record_origin,
        DeviceInitialConditionError::MissingInformation { origin }
        | DeviceInitialConditionError::MalformedDirective { origin, .. }
        | DeviceInitialConditionError::SourceUnavailable { origin, .. }
        | DeviceInitialConditionError::NonFiniteValue { origin, .. }
        | DeviceInitialConditionError::UnresolvedSource { origin, .. }
        | DeviceInitialConditionError::InvalidArity { origin, .. }
        | DeviceInitialConditionError::UnsupportedTarget { origin, .. } => origin,
    }
}

/// Completion symbols from a clean parse: model cards and subcircuits.
fn harvest_symbols(
    netlist: &rspice_core::Netlist,
    messages: MessageCatalog,
) -> Vec<completion::SymbolEntry> {
    let mut symbols = Vec::<completion::SymbolEntry>::new();
    // Two `.if` branches of a subcircuit may each define one name.
    let mut offered = std::collections::HashSet::new();
    for model in &netlist.models {
        let name = rspice_core::netlist::name_without_branches(&model.name).into_owned();
        if !offered.insert(("model", name.to_ascii_uppercase())) {
            continue;
        }
        symbols.push(completion::SymbolEntry {
            name,
            kind: "model",
            detail: model.model_type.to_ascii_uppercase(),
            doc: messages.format(
                MessageId::NetlistModelCardDoc,
                &[
                    ("kind", &model.model_type.to_ascii_uppercase()),
                    (
                        "parameters",
                        &messages.counted(
                            model.params.len()
                                + model.expr_params.len()
                                + model.string_params.len(),
                            MessageId::NetlistParameterCountSingular,
                            MessageId::NetlistParameterCount,
                        ),
                    ),
                ],
            ),
        });
    }
    for subckt in &netlist.subcircuits {
        let name = rspice_core::netlist::name_without_branches(&subckt.name).into_owned();
        if !offered.insert(("subckt", name.to_ascii_uppercase())) {
            continue;
        }
        let doc = format!(".subckt {name} {}", subckt.ports.join(" "));
        symbols.push(completion::SymbolEntry {
            name,
            kind: "subckt",
            detail: messages.counted(
                subckt.ports.len(),
                MessageId::NetlistPortCountSingular,
                MessageId::NetlistPortCount,
            ),
            doc,
        });
    }
    symbols
}

#[cfg(test)]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod library_folder_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod read_include_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod include_shadow_tests {
    use super::*;
    use crate::workbench::code::tests::{SourceHarness, harness};

    /// Two directories on the chain hold the same relative name. The winner
    /// and the shadow both come from the engine's own walk, so the warning
    /// cannot disagree with the deck that would run.
    fn shadowed_fixture(label: &str) -> (std::path::PathBuf, SourceHarness) {
        let root = crate::fixture_root::canonical_temp_dir().join(format!(
            "rspice-include-shadow-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        ));
        let deck_dir = root.join("deck");
        let first = root.join("first");
        let second = root.join("second");
        for directory in [&deck_dir, &first, &second] {
            std::fs::create_dir_all(directory).expect("create shadow fixture directory");
        }
        std::fs::write(first.join("models.lib"), ".model DFIRST D(Is=1e-14)\n")
            .expect("write first library");
        std::fs::write(second.join("models.lib"), ".model DSECOND D(Is=1e-14)\n")
            .expect("write second library");

        let deck_path = deck_dir.join("top.cir");
        let source = "shadow deck\n.include models.lib\n.end\n";
        let chain = rspice_simulation::netlist_preparation::IncludeSearchChain::resolve(
            &[first, second],
            Some(root.as_path()),
        );
        let mut processor = rspice_core::netlist::IncludeProcessor::new(&deck_path);
        chain.apply_to(&mut processor);
        processor
            .expand_content(source, &deck_path)
            .expect("the chain resolves the include");

        let mut harness = harness();
        for dependency in processor.resolved_dependencies() {
            harness.state.source_editing.include_resolutions.insert(
                dependency.requested_path().to_owned(),
                dependency.resolution().clone(),
            );
        }
        (root, harness)
    }

    #[test]
    fn a_shadowed_include_becomes_one_warning_bound_to_its_own_card() {
        let (root, harness) = shadowed_fixture("warned");
        let diagnostics = shadowed_include_diagnostics(
            &harness.state.source_editing.include_resolutions,
            "shadow deck\n.include models.lib\n.end\n",
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(diagnostics[0].line, Some(1));
        assert!(
            diagnostics[0].message.contains("first"),
            "the warning must name the file that won: {}",
            diagnostics[0].message
        );
        assert!(
            diagnostics[0].message.contains("second"),
            "the warning must name the file it shadows: {}",
            diagnostics[0].message
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_include_with_one_candidate_produces_no_warning() {
        let (root, mut harness) = shadowed_fixture("quiet");
        std::fs::remove_file(root.join("second").join("models.lib")).expect("remove the shadow");
        // Re-walk the chain now that only one candidate holds the name.
        let deck_path = root.join("deck").join("top.cir");
        let chain = rspice_simulation::netlist_preparation::IncludeSearchChain::resolve(
            &[root.join("first"), root.join("second")],
            Some(root.as_path()),
        );
        let mut processor = rspice_core::netlist::IncludeProcessor::new(&deck_path);
        chain.apply_to(&mut processor);
        processor
            .expand_content("shadow deck\n.include models.lib\n.end\n", &deck_path)
            .expect("the chain still resolves the include");
        harness.state.source_editing.include_resolutions.clear();
        for dependency in processor.resolved_dependencies() {
            harness.state.source_editing.include_resolutions.insert(
                dependency.requested_path().to_owned(),
                dependency.resolution().clone(),
            );
        }

        assert!(
            shadowed_include_diagnostics(
                &harness.state.source_editing.include_resolutions,
                "shadow deck\n.include models.lib\n.end\n",
                crate::workbench::MessageCatalog::new(
                    crate::workbench::UiTextLocale::EnglishUnitedStates
                ),
            )
            .is_empty()
        );
        std::fs::remove_dir_all(&root).ok();
    }
}
