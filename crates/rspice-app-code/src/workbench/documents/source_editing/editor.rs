//! Language-neutral owned-source editor used by Verilog-A sources and their
//! build settings.
//!
//! It follows the mockup's fixed gutter and non-wrapping code geometry while
//! retaining ordinary `TextEdit` selection, clipboard, IME, and accessibility
//! semantics. Diagnostics are byte-ranged and share the same source identity as
//! the compile/validation receipt that produced them.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Stroke, Ui};

use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Problem;
use crate::workbench::MessageId;
use crate::workbench::text_editor::text_editor_commands::{
    EditorSyntax, line_count_of, queue_caret_position, show_go_to_line, take_reveal_line,
    veriloga_syntax::{LineState, SyntaxClass, SyntaxSpan, VerilogAHighlighter, tokenize_line},
};

use crate::workbench::framework::requests::StandardCommand;
use crate::workbench::text_editor::editor_font;

mod assist;
mod findings;

pub use findings::{FoundIn, IncludedFinding};
use findings::{HeldFinding, HeldFindings};

/// The pop-ups beside an editor scale with the interface, not with its text.
const POPUP_FONT_SIZE: f32 = 11.0;
const CODE_LEFT_PADDING: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceEditorLanguage {
    VerilogA,
    Toml,
}

pub use rspice_vocabulary::diagnostics::{
    DiagnosticSeverity as SourceEditorSeverity, SourceDiagnostic as SourceEditorDiagnostic,
};

#[derive(Debug, Clone)]
pub struct SourceDocumentInteraction {
    pub changed: bool,
    pub cursor_char_index: usize,
    pub selected_char_range: Option<(usize, usize)>,
    /// The source well, for its right-click menu.
    pub response: egui::Response,
    /// What a step to the next or previous finding found, for the page to
    /// say on the status bar.
    pub announcement: Option<String>,
    /// Undo or Redo the editor's own history had no step for: the page steps
    /// the history of the edits it made across the bundle.
    pub unanswered_history: Option<StandardCommand>,
    /// Find in all files was pressed: the page lists the matches in each
    /// file of the bundle.
    pub find_in_files: Option<crate::workbench::text_editor::virtual_text_editor::FindInFiles>,
    /// A step to the next or previous finding went past the last or the
    /// first of this file: the page takes it on to the next file of the
    /// source with findings.
    pub cross_problem: Option<ProblemStep>,
}

/// What a Verilog-A editor knows of the source beyond its own file.
#[derive(Debug, Clone, Copy, Default)]
pub struct VerilogASourceContext<'a> {
    /// The project files its `` `include `` completion offers.
    pub include_files: &'a [String],
    /// The editor's reading of the source, once there is one.
    pub reading: Option<&'a super::veriloga_reading::FileReading>,
    /// The worst finding of each file the shown file includes, marked on
    /// the line that includes it.
    pub included: &'a [IncludedFinding],
    /// Another file of the source has findings: a step past this file's
    /// last finding, or before its first, goes on to that file.
    pub crosses_files: bool,
}

/// Where the text an editor shows stands with the last check of it.
#[derive(Debug, Clone, Copy)]
pub enum EditorFindings<'a> {
    /// A check of the very text the editor shows reported these.
    Current(&'a SourceDiagnosticCollection),
    /// The text changed after the last check. What that check found stays
    /// shown, dimmed as outdated, each finding moved through the edits.
    Outdated,
}

pub fn show_code_document_interaction_versioned(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    source: &mut String,
    source_revision: u64,
    language: SourceEditorLanguage,
    findings: EditorFindings<'_>,
    diagnostic_path: Option<&str>,
    editable: bool,
    messages: crate::workbench::MessageCatalog,
) -> SourceDocumentInteraction {
    show_code_document_impl(
        ui,
        egui::Id::new(id),
        source,
        source_revision,
        language,
        findings,
        diagnostic_path,
        editable,
        messages,
        false,
        VerilogASourceContext::default(),
    )
}

/// The Verilog-A source editor, with what it knows of the source beyond
/// the file it shows.
pub fn show_veriloga_document_versioned(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    source: &mut String,
    source_revision: u64,
    language: SourceEditorLanguage,
    findings: EditorFindings<'_>,
    diagnostic_path: Option<&str>,
    editable: bool,
    messages: crate::workbench::MessageCatalog,
    context: VerilogASourceContext<'_>,
) -> SourceDocumentInteraction {
    show_code_document_impl(
        ui,
        egui::Id::new(id),
        source,
        source_revision,
        language,
        findings,
        diagnostic_path,
        editable,
        messages,
        editable && language == SourceEditorLanguage::VerilogA,
        context,
    )
}

/// Let go of the editor of every source not in `open`, with the findings
/// and the reading of its lines it kept: a file removed, or every file of
/// a project closed. `owner` names the page the editors are on; each
/// source in `open` keeps its caret and undo history.
pub fn release_closed_code_editors(ctx: &egui::Context, owner: &str, open: &[egui::Id]) {
    let owner = egui::Id::new(owner);
    for closed in
        crate::workbench::text_editor::virtual_text_editor::retain_sessions(ctx, owner, open)
    {
        ctx.data_mut(|data| {
            data.remove::<HeldFindings>(closed.with("held-findings"));
            data.remove::<VerilogAHighlighter>(closed.with("veriloga-syntax"));
        });
    }
}

/// Put the caret of the source editor `editor_id` on a one-based line and
/// column the next time it is drawn, scroll it into view and give it the
/// keyboard, so F8 steps on from there. Every way to a place in a source
/// document goes through here: a finding opened from Problems or the
/// inspector, and F8 and Shift+F8.
pub fn reveal_source_location(
    context: &egui::Context,
    editor_id: egui::Id,
    line: usize,
    column: usize,
) {
    queue_caret_position(context, editor_id, line, column);
    context.memory_mut(|memory| memory.request_focus(editor_id));
}

/// The character index a one-based line starts at in `source`, and its
/// width in characters without its line ending.
fn line_extent(source: &str, line: usize) -> (usize, usize) {
    let mut lines = source.split('\n');
    let start = lines
        .by_ref()
        .take(line.saturating_sub(1))
        .map(|text| text.chars().count() + 1)
        .sum::<usize>();
    let width = lines
        .next()
        .map_or(0, |text| text.trim_end_matches('\r').chars().count());
    (start, width)
}

/// The one-based line and column of a character index in `source`.
fn caret_place(source: &str, char_index: usize) -> (usize, usize) {
    source
        .chars()
        .take(char_index)
        .fold((1, 1), |(line, column), character| {
            if character == '\n' {
                (line + 1, 1)
            } else {
                (line, column + 1)
            }
        })
}

/// A step to the next or the previous finding in the focused source
/// document, from wherever its caret is, both wrapping at the document's
/// ends; or a question about the finding at the caret, which stays put.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemStep {
    Next,
    Previous,
    AtCaret,
}

/// The shortcuts and the palette raise a step; the page that draws the
/// focused source editor hands it over just before drawing it.
impl crate::workbench::framework::requests::Request for ProblemStep {
    const DRAIN: crate::workbench::framework::requests::Drain =
        crate::workbench::framework::requests::Drain::SourceEditor;
}

/// Hand `step` to the editor `editor_id`, which takes it the next time it is
/// drawn.
pub fn queue_problem_step(context: &egui::Context, editor_id: egui::Id, step: ProblemStep) {
    context.data_mut(|data| data.insert_temp(problem_step_id(editor_id), step));
    context.request_repaint();
}

/// The step queued for the editor `editor_id`, taken once.
pub fn take_problem_step(context: &egui::Context, editor_id: egui::Id) -> Option<ProblemStep> {
    let id = problem_step_id(editor_id);
    context.data_mut(|data| {
        let step = data.get_temp::<ProblemStep>(id);
        data.remove::<ProblemStep>(id);
        step
    })
}

fn problem_step_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("problem-step")
}

fn reported_caret_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("reported-caret")
}

/// The finding a step stopped on, and where it left the caret: a second
/// step from there moves on from it, even past findings at the same place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LastProblemStep {
    index: usize,
    place: (usize, usize),
}

/// Which of `places` (one-based line and optional column, in source order)
/// a step from the caret at `caret_index` lands on in the editor
/// `editor_id`: the first finding after the caret, or the last before it,
/// each wrapping to the other end. The caller moves the caret there. A
/// question about the caret moves nowhere and lands on none.
pub fn problem_step_index(
    context: &egui::Context,
    editor_id: egui::Id,
    source: &str,
    places: &[(usize, Option<usize>)],
    caret_index: usize,
    step: ProblemStep,
) -> Option<usize> {
    problem_step_landing(context, editor_id, source, places, caret_index, step)
        .map(|(index, _)| index)
}

/// [`problem_step_index`], and whether the step wrapped round: went past
/// the last finding to the first, or before the first to the last.
fn problem_step_landing(
    context: &egui::Context,
    editor_id: egui::Id,
    source: &str,
    places: &[(usize, Option<usize>)],
    caret_index: usize,
    step: ProblemStep,
) -> Option<(usize, bool)> {
    let count = places.len();
    if count == 0 || step == ProblemStep::AtCaret {
        return None;
    }
    // Where the caret lands on a place: on its column, kept within the line,
    // or at the line's start when the finding names no column.
    let landing = |(line, column): (usize, Option<usize>)| {
        let (_, width) = line_extent(source, line);
        (line, column.map_or(1, |column| column.clamp(1, width + 1)))
    };
    let caret = caret_place(source, caret_index);
    let last_id = editor_id.with("last-problem-step");
    let last = context
        .data(|data| data.get_temp::<LastProblemStep>(last_id))
        .filter(|last| last.place == caret && last.index < count)
        .map(|last| last.index);
    let (index, wrapped) = match (last, step) {
        (Some(index), ProblemStep::Next) => ((index + 1) % count, index + 1 == count),
        (Some(index), ProblemStep::Previous) => ((index + count - 1) % count, index == 0),
        (None, ProblemStep::Next) => places
            .iter()
            .position(|place| landing(*place) > caret)
            .map_or((0, true), |index| (index, false)),
        (None, ProblemStep::Previous) => places
            .iter()
            .rposition(|place| landing(*place) < caret)
            .map_or((count - 1, true), |index| (index, false)),
        (_, ProblemStep::AtCaret) => return None,
    };
    context.data_mut(|data| {
        data.insert_temp(
            last_id,
            LastProblemStep {
                index,
                place: landing(places[index]),
            },
        );
    });
    Some((index, wrapped))
}

/// What a step to a finding came to.
enum StepOutcome {
    /// It moved, or answered, and says so.
    Said(String),
    /// It went past this file's findings, to be taken on to another file.
    Crossed(ProblemStep),
}

/// What a step says it reached: "Error 2 of 5, line 14: …".
pub fn problem_step_announcement(
    messages: crate::workbench::MessageCatalog,
    severity: SourceEditorSeverity,
    index: usize,
    count: usize,
    line: usize,
    message: &str,
) -> String {
    messages.format(
        MessageId::SourceDiagnosticStep,
        &[
            ("severity", &severity_title(severity, messages)),
            ("index", &(index + 1).to_string()),
            ("count", &count.to_string()),
            ("line", &line.to_string()),
            ("message", message),
        ],
    )
}

/// What a step says it reached in another file: "Error 1 of 3 in
/// a.vams, line 2: …".
pub(crate) fn problem_step_in_file_announcement(
    messages: crate::workbench::MessageCatalog,
    severity: SourceEditorSeverity,
    index: usize,
    count: usize,
    file: &str,
    line: usize,
    message: &str,
) -> String {
    messages.format(
        MessageId::SourceDiagnosticStepInFile,
        &[
            ("severity", &severity_title(severity, messages)),
            ("index", &(index + 1).to_string()),
            ("count", &count.to_string()),
            ("file", file),
            ("line", &line.to_string()),
            ("message", message),
        ],
    )
}

/// What "Show problem at caret" says of a finding: its severity, code,
/// place and message, and whether it was found before the latest edits.
pub fn problem_at_caret_announcement(
    messages: crate::workbench::MessageCatalog,
    severity: SourceEditorSeverity,
    code: &str,
    (line, column): (usize, usize),
    message: &str,
    outdated: bool,
) -> String {
    messages.format(
        if outdated {
            MessageId::SourceDiagnosticAtCaretOutdated
        } else {
            MessageId::SourceDiagnosticAtCaret
        },
        &[
            ("severity", &severity_title(severity, messages)),
            ("code", code),
            ("line", &line.to_string()),
            ("column", &column.to_string()),
            ("message", message),
        ],
    )
}

/// What "Show problem at caret" says of a held finding. A finding of an
/// included file, held on the line that includes it, is placed where it was
/// found, not on the include line.
fn held_finding_announcement(
    messages: crate::workbench::MessageCatalog,
    held: &HeldFindings,
    finding: &HeldFinding,
) -> String {
    let Some(found) = &finding.found else {
        let (line, column) = held.line_column(finding.range.start);
        return problem_at_caret_announcement(
            messages,
            finding.severity,
            &finding.code,
            (line + 1, column + 1),
            &finding.message,
            held.is_outdated(),
        );
    };
    messages.format(
        if held.is_outdated() {
            MessageId::SourceDiagnosticAtCaretInFileOutdated
        } else {
            MessageId::SourceDiagnosticAtCaretInFile
        },
        &[
            ("severity", &severity_title(finding.severity, messages)),
            ("code", &finding.code),
            ("file", &found.file),
            ("line", &found.line.to_string()),
            ("column", &found.column.to_string()),
            ("message", &found.message),
        ],
    )
}

/// Move the caret of `editor_id` to the finding `step` reaches in this
/// document and say which it is, or say what the finding at the caret is.
fn step_to_problem(
    context: &egui::Context,
    editor_id: egui::Id,
    source: &str,
    findings: &HeldFindings,
    step: ProblemStep,
    messages: crate::workbench::MessageCatalog,
    crosses_files: bool,
) -> StepOutcome {
    let caret = context
        .data(|data| data.get_temp::<usize>(reported_caret_id(editor_id)))
        .unwrap_or(0);
    if step == ProblemStep::AtCaret {
        return StepOutcome::Said(findings.at_caret(caret).map_or_else(
            || messages.text(MessageId::SourceDiagnosticNoneAtCaret),
            |finding| held_finding_announcement(messages, findings, finding),
        ));
    }
    let located = findings.iter().collect::<Vec<_>>();
    let places = located
        .iter()
        .map(|finding| {
            let (line, column) = findings.line_column(finding.range.start);
            (line + 1, Some(column + 1))
        })
        .collect::<Vec<_>>();
    let Some((index, wrapped)) =
        problem_step_landing(context, editor_id, source, &places, caret, step)
    else {
        return if crosses_files {
            StepOutcome::Crossed(step)
        } else {
            StepOutcome::Said(messages.text(MessageId::SourceDiagnosticNone))
        };
    };
    if wrapped && crosses_files {
        return StepOutcome::Crossed(step);
    }
    let (line, column) = places[index];
    reveal_source_location(context, editor_id, line, column.unwrap_or(1));
    let finding = located[index];
    // A finding of an included file, held on the line that includes it,
    // names the place it was found, not the include line.
    StepOutcome::Said(match &finding.found {
        Some(found) => problem_step_in_file_announcement(
            messages,
            finding.severity,
            index,
            located.len(),
            &found.file,
            found.line,
            &found.message,
        ),
        None => problem_step_announcement(
            messages,
            finding.severity,
            index,
            located.len(),
            line,
            &finding.message,
        ),
    })
}

fn show_code_document_impl(
    ui: &mut Ui,
    editor_id: egui::Id,
    source: &mut String,
    source_revision: u64,
    language: SourceEditorLanguage,
    findings: EditorFindings<'_>,
    diagnostic_path: Option<&str>,
    editable: bool,
    messages: crate::workbench::MessageCatalog,
    // The page searches the bundle's other files: the find bar offers
    // Find in all files.
    searches_bundle: bool,
    context: VerilogASourceContext<'_>,
) -> SourceDocumentInteraction {
    let VerilogASourceContext {
        include_files,
        reading,
        included,
        crosses_files,
    } = context;
    // The findings shown are the last check's, kept through the edits made
    // since it ran.
    let held_id = editor_id.with("held-findings");
    let mut held = ui
        .ctx()
        .data_mut(|data| data.remove_temp::<HeldFindings>(held_id))
        .unwrap_or_default();
    match findings {
        EditorFindings::Current(diagnostics) => held.take_current(
            source,
            source_revision,
            std::ptr::from_ref(diagnostics).addr(),
            &diagnostics.view(diagnostic_path),
            included,
        ),
        EditorFindings::Outdated => held.keep_through_edits(source, source_revision),
    }
    // Before the reveal is taken, so the step lands in this frame.
    let stepped = take_problem_step(ui.ctx(), editor_id).map(|step| {
        step_to_problem(
            ui.ctx(),
            editor_id,
            source,
            &held,
            step,
            messages,
            crosses_files,
        )
    });
    let (announcement, cross_problem) = match stepped {
        Some(StepOutcome::Said(said)) => (Some(said), None),
        Some(StepOutcome::Crossed(step)) => (None, Some(step)),
        None => (None, None),
    };
    let revealed = take_reveal_line(ui, editor_id, || line_count_of(source));
    let requested_line =
        revealed.or_else(|| show_go_to_line(ui, editor_id, || line_count_of(source), messages));
    let tokens = Tokens::get(ui.ctx());
    let colors = tokens.color;
    let text_size = editor_font::text_size(ui.ctx());
    let font = theme::mono(text_size, FontWeight::Regular);
    let syntax = match language {
        SourceEditorLanguage::VerilogA => EditorSyntax::VerilogA,
        SourceEditorLanguage::Toml => EditorSyntax::Toml,
    };
    let edited_lines = std::collections::HashSet::new();
    let accessible_label = messages.text(match (language, editable) {
        (SourceEditorLanguage::VerilogA, true) => MessageId::EditorVerilogASourceEditor,
        (SourceEditorLanguage::VerilogA, false) => MessageId::EditorVerilogASourceViewer,
        (SourceEditorLanguage::Toml, true) => MessageId::EditorTomlManifestEditor,
        (SourceEditorLanguage::Toml, false) => MessageId::EditorTomlManifestViewer,
    });
    let style = crate::workbench::text_editor::virtual_text_editor::VirtualEditorStyle {
        accessible_label: &accessible_label,
        messages,
        font: font.clone(),
        line_height: editor_font::line_height(text_size),
        gutter_width: editor_font::gutter_width(text_size),
        code_left_padding: CODE_LEFT_PADDING,
        background: colors.bg_inset,
        hover_background: colors.bg_hover,
        active_background: colors.syntax.current_line,
        selection_background: colors.syntax.selection,
        text: colors.text,
        text_dim: colors.text_dim,
        text_faint: colors.text_faint,
        border: colors.border,
        accent: colors.accent,
        error: colors.err,
        warning: colors.warn,
        edited_lines: &edited_lines,
        cross_probe_line: None,
        marks: held.marks(),
        marks_outdated: held.is_outdated(),
        occurrences: &[],
        owner_history: false,
        find_in_files: searches_bundle,
    };
    // The reading of each line is kept between frames, so a frame reads
    // only the lines it shows.
    let highlighter_id = editor_id.with("veriloga-syntax");
    let mut highlighter = (language == SourceEditorLanguage::VerilogA).then(|| {
        ui.ctx()
            .data_mut(|data| data.remove_temp::<VerilogAHighlighter>(highlighter_id))
            .unwrap_or_default()
    });
    let assist_keys = (language == SourceEditorLanguage::VerilogA)
        .then(|| assist::consume_keys(ui, editor_id, editable));
    let mut text = crate::workbench::text_editor::virtual_text_editor::string_owner_text(
        ui.ctx(),
        editor_id,
        source_revision,
        source,
    );
    let output = crate::workbench::text_editor::virtual_text_editor::show_virtual_text_editor(
        ui,
        editor_id,
        &mut text,
        editable,
        syntax,
        requested_line,
        &style,
        |_, row, font| match highlighter.as_mut() {
            Some(highlighter) => {
                let (spans, line) = highlighter.line(row.document, row.logical_line);
                match reading {
                    // A line a conditional leaves out of the compile is
                    // faint; a name the source declares takes the ink of
                    // what it declares.
                    Some(reading) if reading.inactive_line(row.logical_line) => {
                        faint_row_job(row.text, font, &colors)
                    }
                    Some(reading) => {
                        let spans = read_spans(&spans, &reading.line_words(row.logical_line));
                        veriloga_row_job(&spans, &line, row.text, row.first_column, font, &colors)
                    }
                    None => {
                        veriloga_row_job(&spans, &line, row.text, row.first_column, font, &colors)
                    }
                }
            }
            // Coloured from the line's start, then cut to the part shown.
            None => {
                let line = row.line();
                row.shown_part(&line, layout_job(&line, language, font, &[], &colors))
            }
        },
        |logical_line| {
            held.worst_on_line(logical_line)
                .and_then(|finding| diagnostic_problem(finding.severity))
        },
        |logical_line| {
            held.worst_on_line(logical_line)
                .map(|finding| line_diagnostic_description(finding, messages))
        },
    );
    if output.changed {
        *source = String::from(&text);
    }
    let assist_answer = assist_keys
        .zip(highlighter.as_mut())
        .map(|(keys, highlighter)| {
            assist::show(
                ui,
                editor_id,
                &assist::AssistFrame {
                    source,
                    text: &text,
                    reading,
                    source_revision,
                    editable,
                    include_files,
                    messages,
                },
                &output,
                keys,
                &mut assist::HighlightedLines {
                    text: &text,
                    highlighter,
                },
            )
        });
    crate::workbench::text_editor::virtual_text_editor::keep_string_owner_text(
        ui.ctx(),
        editor_id,
        (!output.changed).then_some(source_revision),
        text,
    );
    // The findings under the pointer, while the text they were placed in
    // is the text on screen, and what the name under it is.
    if let Some(char_index) = output.hover_char_index
        && !output.changed
    {
        let covering = held.covering(char_index);
        let information = assist_answer
            .as_ref()
            .and_then(|answer| answer.hover.as_ref());
        if !covering.is_empty() || information.is_some() {
            output.response.clone().on_hover_ui_at_pointer(|ui| {
                if !covering.is_empty() {
                    findings_tooltip(ui, &held, &covering, messages, &colors);
                }
                if let Some(information) = information {
                    ui.set_max_width(420.0);
                    assist::information_body(ui, information, &colors);
                }
            });
        }
    }
    // A finding's mark in the margin: the line's findings while the
    // pointer is over it, and the caret taken to the worst of them, said
    // as Show problem at caret says it, on a click.
    if let Some(line) = output.hovered_problem_line {
        let on_line = held.on_line(line);
        if !on_line.is_empty() {
            output.response.clone().on_hover_ui_at_pointer(|ui| {
                findings_tooltip(ui, &held, &on_line, messages, &colors);
            });
        }
    }
    let mark_announcement = output.clicked_problem_line.and_then(|line| {
        let finding = held.worst_on_line(line)?;
        let (line, column) = held.line_column(finding.range.start);
        reveal_source_location(ui.ctx(), editor_id, line + 1, column + 1);
        Some(held_finding_announcement(messages, &held, finding))
    });
    let announcement = announcement
        .or(mark_announcement)
        .or_else(|| {
            (output.refused_edit && language == SourceEditorLanguage::VerilogA)
                .then(|| messages.text(MessageId::SourceHeaderReadOnly))
        })
        .or_else(|| assist_answer.and_then(|answer| answer.announcement))
        .or_else(|| {
            output.paste_refused.then(|| {
                crate::workbench::text_editor::virtual_text_editor::paste_refused_text(
                    ui.ctx(),
                    messages,
                )
            })
        });
    ui.ctx().data_mut(|data| {
        data.insert_temp(reported_caret_id(editor_id), output.cursor_char_index);
        data.insert_temp(held_id, held);
        if let Some(highlighter) = highlighter {
            data.insert_temp(highlighter_id, highlighter);
        }
    });
    SourceDocumentInteraction {
        changed: output.changed,
        cursor_char_index: output.cursor_char_index,
        selected_char_range: output.selected_char_range,
        response: output.response,
        announcement,
        unanswered_history: output.unanswered_history,
        find_in_files: output.find_in_files,
        cross_problem,
    }
}

fn layout_job(
    source: &str,
    language: SourceEditorLanguage,
    font: FontId,
    diagnostics: &[SourceEditorDiagnostic],
    colors: &crate::ui::palette::Palette,
) -> LayoutJob {
    let mut job = LayoutJob {
        break_on_newline: true,
        ..Default::default()
    };
    job.wrap.max_width = f32::INFINITY;
    let mut byte_offset = 0;
    let mut state = LineState::default();
    for segment in source.split_inclusive('\n') {
        let (line, newline) = segment
            .strip_suffix('\n')
            .map_or((segment, ""), |line| (line, "\n"));
        if language == SourceEditorLanguage::VerilogA {
            let (spans, exit) = tokenize_line(line, state);
            state = exit;
            append_classified(&mut job, &spans, line, 0..line.len(), &font, colors);
        } else {
            highlight_line(
                &mut job,
                line,
                language,
                byte_offset,
                &font,
                diagnostics,
                colors,
            );
        }
        if !newline.is_empty() {
            append(&mut job, newline, font.clone(), colors.text, Stroke::NONE);
        }
        byte_offset += segment.len();
    }
    if source.is_empty() {
        append(&mut job, "", font, colors.text, Stroke::NONE);
    }
    job
}

/// Lay out the part of a Verilog-A line a row shows: `line` is the whole
/// line, classified as `spans`, and `shown` the part of it from character
/// `first_column`. The classes come from the whole line, so a row scrolled
/// sideways colours a string or a comment it starts inside of.
fn veriloga_row_job(
    spans: &[SyntaxSpan],
    line: &str,
    shown: &str,
    first_column: usize,
    font: FontId,
    colors: &crate::ui::palette::Palette,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let start = line
        .char_indices()
        .nth(first_column)
        .map_or(line.len(), |(index, _)| index);
    let end = start + shown.len();
    if line.get(start..end) == Some(shown) {
        append_classified(&mut job, spans, line, start..end, &font, colors);
    } else {
        // The row is not the line this frame read: lay it out plainly
        // rather than colour the wrong text.
        append(&mut job, shown, font, colors.text, Stroke::NONE);
    }
    job
}

/// A row of a line the compile leaves out, all in the faint ink.
fn faint_row_job(shown: &str, font: FontId, colors: &crate::ui::palette::Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    append(&mut job, shown, font, colors.text_faint, Stroke::NONE);
    job
}

/// `spans` with what the reading knows of the line's words: a name the
/// source declares as a discipline, a nature or an access function takes
/// the discipline ink; any other name it declares is a name, whatever word
/// it is spelled as (`real current;`); and the use of a macro nothing
/// defines is plain text, not a macro's.
fn read_spans(
    spans: &[SyntaxSpan],
    words: &[(std::ops::Range<usize>, super::veriloga_reading::ReadWord)],
) -> Vec<SyntaxSpan> {
    use super::veriloga_reading::ReadWord;
    use rspice_veriloga::source_reading::SymbolKind;
    spans
        .iter()
        .map(|span| {
            let read = words
                .iter()
                .find(|(range, _)| *range == span.range)
                .map(|(_, word)| *word);
            let class = match read {
                Some(ReadWord::Declared(
                    SymbolKind::Discipline | SymbolKind::Nature | SymbolKind::Access,
                )) => SyntaxClass::Discipline,
                Some(ReadWord::Declared(SymbolKind::Module)) | None => span.class,
                Some(ReadWord::Declared(_))
                    if matches!(
                        span.class,
                        SyntaxClass::Keyword
                            | SyntaxClass::Discipline
                            | SyntaxClass::AnalogOperator
                            | SyntaxClass::Function
                    ) =>
                {
                    SyntaxClass::Text
                }
                Some(ReadWord::Declared(_)) => span.class,
                Some(ReadWord::UndefinedMacro) => SyntaxClass::Text,
            };
            SyntaxSpan {
                range: span.range.clone(),
                class,
            }
        })
        .collect()
}

/// Append `line[shown]` to `job`, each stretch in the ink of its class.
fn append_classified(
    job: &mut LayoutJob,
    spans: &[SyntaxSpan],
    line: &str,
    shown: std::ops::Range<usize>,
    font: &FontId,
    colors: &crate::ui::palette::Palette,
) {
    let mut cursor = shown.start;
    for span in spans {
        let from = span.range.start.max(cursor);
        let to = span.range.end.min(shown.end);
        if from >= to {
            continue;
        }
        if cursor < from {
            append(
                job,
                &line[cursor..from],
                font.clone(),
                colors.text,
                Stroke::NONE,
            );
        }
        append(
            job,
            &line[from..to],
            font.clone(),
            syntax_color(span.class, colors),
            Stroke::NONE,
        );
        cursor = to;
    }
    if cursor < shown.end {
        append(
            job,
            &line[cursor..shown.end],
            font.clone(),
            colors.text,
            Stroke::NONE,
        );
    }
    if shown.is_empty() {
        append(job, "", font.clone(), colors.text, Stroke::NONE);
    }
}

/// The ink a Verilog-A syntax class is painted in.
const fn syntax_color(class: SyntaxClass, colors: &crate::ui::palette::Palette) -> Color32 {
    let syntax = &colors.syntax;
    match class {
        SyntaxClass::Text => colors.text,
        SyntaxClass::Keyword => syntax.keyword,
        SyntaxClass::Discipline => syntax.discipline,
        SyntaxClass::SystemTask => syntax.system,
        SyntaxClass::AnalogOperator => syntax.analog_operator,
        SyntaxClass::Function => syntax.system,
        SyntaxClass::Contribution => syntax.contribution,
        SyntaxClass::Number => syntax.number,
        SyntaxClass::String => syntax.string,
        SyntaxClass::Comment => syntax.comment,
        SyntaxClass::Directive => syntax.directive,
        SyntaxClass::Macro => syntax.macro_use,
        SyntaxClass::Attribute => syntax.attribute,
        SyntaxClass::ModuleName => syntax.module_name,
        SyntaxClass::PortName => syntax.port_name,
        SyntaxClass::ParameterName => syntax.parameter_name,
    }
}

fn highlight_line(
    job: &mut LayoutJob,
    line: &str,
    language: SourceEditorLanguage,
    line_start: usize,
    font: &FontId,
    diagnostics: &[SourceEditorDiagnostic],
    colors: &crate::ui::palette::Palette,
) {
    let mut cursor = 0;
    while cursor < line.len() {
        let rest = &line[cursor..];
        let (length, color) = next_token(rest, language, colors);
        let length = length.max(rest.chars().next().map_or(0, char::len_utf8));
        let end = (cursor + length).min(line.len());
        let range = (line_start + cursor)..(line_start + end);
        let severity = diagnostics
            .iter()
            .filter_map(|diagnostic| {
                let diagnostic_range = diagnostic.byte_range.as_ref()?;
                (diagnostic_range.start < range.end && range.start < diagnostic_range.end)
                    .then_some(diagnostic.severity)
            })
            .max();
        let underline = severity.map_or(Stroke::NONE, |severity| {
            Stroke::new(
                1.0,
                diagnostic_color(severity, colors.err, colors.warn, colors.text_faint),
            )
        });
        append(job, &line[cursor..end], font.clone(), color, underline);
        cursor = end;
    }
}

fn next_token(
    text: &str,
    language: SourceEditorLanguage,
    colors: &crate::ui::palette::Palette,
) -> (usize, Color32) {
    if text.starts_with("//") || text.starts_with('#') {
        return (text.len(), colors.text_faint);
    }
    if let Some(quote) = text
        .chars()
        .next()
        .filter(|character| *character == '"' || *character == '\'')
    {
        let mut escaped = false;
        for (index, character) in text.char_indices().skip(1) {
            if !escaped && character == quote {
                return (index + character.len_utf8(), colors.warn);
            }
            escaped = !escaped && character == '\\';
            if character != '\\' {
                escaped = false;
            }
        }
        return (text.len(), colors.warn);
    }
    let first = text.chars().next().unwrap_or_default();
    if first.is_ascii_digit() {
        let length = text
            .char_indices()
            .take_while(|(_, ch)| {
                ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-' | ':')
            })
            .last()
            .map_or(first.len_utf8(), |(index, ch)| index + ch.len_utf8());
        return (length, colors.traces[2]);
    }
    if first.is_alphabetic() || matches!(first, '_' | '$' | '`') {
        let length = text
            .char_indices()
            .take_while(|(_, ch)| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '`' | '-'))
            .last()
            .map_or(first.len_utf8(), |(index, ch)| index + ch.len_utf8());
        let color = match language {
            SourceEditorLanguage::Toml
                if text[length..].trim_start().starts_with(':')
                    || text[length..].trim_start().starts_with('=') =>
            {
                colors.net_label
            }
            _ => colors.text,
        };
        return (length, color);
    }
    (first.len_utf8(), colors.text)
}

fn append(job: &mut LayoutJob, text: &str, font: FontId, color: Color32, underline: Stroke) {
    let line_height = editor_font::line_height(font.size);
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: font,
            color,
            line_height: Some(line_height),
            underline,
            ..Default::default()
        },
    );
}

/// A finding's severity as the word that opens a sentence about it.
pub fn severity_title(
    severity: SourceEditorSeverity,
    messages: crate::workbench::MessageCatalog,
) -> String {
    messages.text(match severity {
        SourceEditorSeverity::Error => MessageId::SourceDiagnosticSeverityError,
        SourceEditorSeverity::Warning => MessageId::SourceDiagnosticSeverityWarning,
        SourceEditorSeverity::Info => MessageId::SourceDiagnosticSeverityInformation,
        SourceEditorSeverity::Hint => MessageId::SourceDiagnosticSeverityHint,
    })
}

/// What a screen reader hears for a source line that has a finding: its
/// severity and its message, so the line says what is wrong with it. A
/// finding of an included file, held on the line that includes it, says
/// where it was found.
fn line_diagnostic_description(
    finding: &HeldFinding,
    messages: crate::workbench::MessageCatalog,
) -> String {
    let severity = severity_title(finding.severity, messages);
    match &finding.found {
        Some(found) => messages.format(
            MessageId::EditorAccessibleLineDiagnosticInFile,
            &[
                ("severity", &severity),
                ("file", &found.file),
                ("line", &found.line.to_string()),
                ("column", &found.column.to_string()),
                ("message", &found.message),
            ],
        ),
        None => messages.format(
            MessageId::EditorAccessibleLineDiagnostic,
            &[("severity", &severity), ("message", &finding.message)],
        ),
    }
}

/// The findings under the pointer: for each, its severity, code and place
/// over its message, and a word when they were found before the latest edits.
fn findings_tooltip(
    ui: &mut Ui,
    held: &HeldFindings,
    covering: &[&HeldFinding],
    messages: crate::workbench::MessageCatalog,
    colors: &crate::ui::palette::Palette,
) {
    ui.set_max_width(420.0);
    for finding in covering {
        let severity = severity_title(finding.severity, messages);
        // A finding of an included file, held on the line that includes it,
        // is placed where it was found.
        let (place, message) = match &finding.found {
            Some(found) => (
                messages.format(
                    MessageId::SourceDiagnosticHoverPlaceInFile,
                    &[
                        ("severity", &severity),
                        ("code", &finding.code),
                        ("file", &found.file),
                        ("line", &found.line.to_string()),
                        ("column", &found.column.to_string()),
                    ],
                ),
                found.message.as_ref(),
            ),
            None => {
                let (line, column) = held.line_column(finding.range.start);
                (
                    messages.format(
                        MessageId::SourceDiagnosticHoverPlace,
                        &[
                            ("severity", &severity),
                            ("code", &finding.code),
                            ("line", &(line + 1).to_string()),
                            ("column", &(column + 1).to_string()),
                        ],
                    ),
                    finding.message.as_ref(),
                )
            }
        };
        // The place is one line, however long the file's name: the tooltip
        // widens to it rather than leave a number alone on a second line.
        ui.add(
            egui::Label::new(
                egui::RichText::new(place)
                    .font(theme::mono(POPUP_FONT_SIZE, FontWeight::Medium))
                    .color(colors.text_dim),
            )
            .extend(),
        );
        ui.label(egui::RichText::new(message).color(colors.text));
    }
    if held.is_outdated() {
        ui.label(
            egui::RichText::new(messages.text(MessageId::SourceDiagnosticOutdated))
                .color(colors.text_dim),
        );
    }
}

/// The gutter mark a diagnostic earns: only a warning or an error is marked.
/// A note or a hint keeps its squiggle and leaves the gutter alone.
const fn diagnostic_problem(severity: SourceEditorSeverity) -> Option<Problem> {
    match severity {
        SourceEditorSeverity::Error => Some(Problem::Failure),
        SourceEditorSeverity::Warning => Some(Problem::Warning),
        SourceEditorSeverity::Info | SourceEditorSeverity::Hint => None,
    }
}

/// The squiggle under the offending text: an error or a warning in its own
/// colour, a note or a hint in the faint neutral, since neither is a problem.
const fn diagnostic_color(
    severity: SourceEditorSeverity,
    error: Color32,
    warning: Color32,
    neutral: Color32,
) -> Color32 {
    match severity {
        SourceEditorSeverity::Hint | SourceEditorSeverity::Info => neutral,
        SourceEditorSeverity::Warning => warning,
        SourceEditorSeverity::Error => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The character index of a one-based line and column in `source`, the
    /// column kept within the line.
    fn char_index_at(source: &str, line: usize, column: usize) -> usize {
        let (start, width) = line_extent(source, line);
        start + column.saturating_sub(1).min(width)
    }

    /// F8 from a caret goes to the first finding after it and Shift+F8 to
    /// the last before it, both wrapping; two findings at one place are
    /// stepped through one after the other rather than skipped.
    #[test]
    fn a_problem_step_moves_on_from_the_caret_and_through_shared_places() {
        let context = egui::Context::default();
        let editor = egui::Id::new("problem-step-test");
        let source = "a\nbb = cc;\nd\n";
        // Line 2 column 6 twice, then line 3 with no column.
        let places = [(2, Some(6)), (2, Some(6)), (3, None)];
        let caret_at = |line, column| char_index_at(source, line, column);
        let step = |caret, step| {
            problem_step_index(&context, editor, source, &places, caret, step)
                .expect("a document with findings")
        };

        assert_eq!(step(caret_at(1, 1), ProblemStep::Next), 0);
        // The caret now stands on the shared place: the second there is next.
        assert_eq!(step(caret_at(2, 6), ProblemStep::Next), 1);
        assert_eq!(step(caret_at(2, 6), ProblemStep::Next), 2);
        assert_eq!(step(caret_at(3, 1), ProblemStep::Next), 0, "wraps");
        // A caret the reader moved is stepped from where it now is.
        assert_eq!(step(caret_at(3, 2), ProblemStep::Previous), 2);
        assert_eq!(step(caret_at(1, 1), ProblemStep::Previous), 2, "wraps");
        assert_eq!(
            problem_step_index(&context, editor, source, &[], 0, ProblemStep::Next),
            None
        );
        // A column past the line's end lands at its end.
        assert_eq!(char_index_at(source, 2, 40), caret_at(2, 9));
        assert_eq!(caret_place(source, caret_at(2, 6)), (2, 6));
    }

    /// A Verilog-A row wears the syntax inks of the theme it is drawn in, and
    /// a row scrolled sideways keeps the class of the text it starts inside.
    #[test]
    fn veriloga_rows_wear_the_syntax_inks_of_their_theme() {
        let line = "  parameter real gain = 10k; // open loop";
        let (spans, _) = tokenize_line(line, LineState::default());
        let font = FontId::monospace(POPUP_FONT_SIZE);
        let colors = crate::ui::palette::INSTRUMENT_DARK;
        let job = veriloga_row_job(&spans, line, line, 0, font.clone(), &colors);
        let ink = |text: &str| {
            let start = line.find(text).expect("the text is on the line");
            job.format_at_byte(egui::epaint::text::ByteIndex(start))
                .color
        };
        let syntax = colors.syntax;
        assert_eq!(ink("parameter"), syntax.keyword);
        assert_eq!(ink("gain"), syntax.parameter_name);
        assert_eq!(ink("10k"), syntax.number);
        assert_eq!(ink("// open"), syntax.comment);
        assert_eq!(ink("="), colors.text);
        // Scrolled to start inside the comment, the row is still comment.
        let shown = &line[line.find("open").expect("the comment")..];
        let first_column = line[..line.len() - shown.len()].chars().count();
        let job = veriloga_row_job(&spans, line, shown, first_column, font.clone(), &colors);
        assert_eq!(job.text, shown);
        assert!(
            job.sections
                .iter()
                .all(|section| section.format.color == syntax.comment)
        );
    }

    #[test]
    fn serialized_editor_diagnostic_contains_the_complete_canonical_contract() {
        let diagnostic = SourceEditorDiagnostic::current(
            "rspice.veriloga.compiler",
            "VA-100",
            SourceEditorSeverity::Hint,
            "consider a bounded sweep",
            "The current range is large.",
            Some("gain.va".to_owned()),
            Some("analog V(p) <+ 1;\n".to_owned()),
            Some(0..4),
            Some(1),
            Some(1),
        )
        .bind_validation("document-1", 7, "validation-7");
        let value = serde_json::to_value(diagnostic).unwrap();
        for field in [
            "diagnosticId",
            "code",
            "severity",
            "source",
            "documentId",
            "range",
            "message",
            "details",
            "relatedLocations",
            "quickFixes",
            "suppression",
            "revision",
            "validationId",
            "currentness",
            "affectedConsumers",
        ] {
            assert!(value.get(field).is_some(), "missing {field}");
        }
        assert_eq!(value["revision"], 7);
        assert_eq!(value["currentness"], "current");
    }
}
