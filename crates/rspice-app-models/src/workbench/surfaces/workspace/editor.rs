//! A model open for editing, in a document tab of its own: its text over
//! its parameters on the left, kept in step both ways, and its curves on
//! the right, drawn from the text as it stands.

use std::path::PathBuf;

use egui::text::{LayoutJob, TextFormat};
use egui::{FontId, Rect, Ui, UiBuilder, pos2, vec2};

use crate::state::TextSnapshot;
use crate::state::model_library::LibraryPartKind;
use crate::ui::palette::Palette;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{CellEditor, EditOutcome, TableState};
use crate::ui::widgets::{ActionPlace, PageBar, Problem, bar_actions, bar_button};
use crate::workbench::design_system::section_header;
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;
use rspice_app_workbench::workbench::text_editor::editor_font;
use rspice_app_workbench::workbench::text_editor::text_editor_commands::EditorSyntax;
use rspice_app_workbench::workbench::text_editor::virtual_text_editor::{
    SourceMark, VirtualEditorStyle, show_virtual_text_editor,
};

use super::card::{self, ParameterRow};
use super::catalog::{Catalog, Kept, PartForm, PartRow};

/// One model open for editing.
#[derive(Debug, Clone)]
pub struct ModelDocument {
    /// The catalog key of the part it was opened from, or its own for a new
    /// model.
    pub key: String,
    pub name: String,
    /// The card its curves are drawn from: its own name, or its first size
    /// bin's.
    pub card: String,
    /// The library the part was read from.
    pub library: Option<String>,
    /// Where the model is written, as its tab's line says it.
    pub source_name: String,
    pub path: Option<PathBuf>,
    pub subcircuit: bool,
    /// A part of a file the project reads but does not own: its text is
    /// shown, and editing it starts a copy in the project.
    pub read_only: bool,
    /// Written here and never saved.
    pub new: bool,
    pub text: TextSnapshot,
    /// The text as last saved.
    pub saved: String,
    pub undo: Vec<String>,
    pub redo: Vec<String>,
    /// The value being typed into the parameter table: its row and text.
    pub editing: Option<(usize, String, bool)>,
    pub table: TableState,
}

impl ModelDocument {
    /// The text has changes not saved.
    pub fn dirty(&self) -> bool {
        !self.text.equals_str(&self.saved)
    }

    fn replace(&mut self, text: String) {
        self.undo.push(self.text.to_string());
        self.redo.clear();
        self.text = TextSnapshot::from(text);
    }
}

/// Open `part` in its own document, or bring its document forward.
pub fn open_part(workspace: &mut super::ModelsWorkspace, catalog: &Catalog, part: &PartRow) {
    if !workspace
        .documents
        .iter()
        .any(|document| document.key == part.key)
    {
        let text = part.text.clone().unwrap_or_default();
        let owned = catalog
            .source(&part.source)
            .is_some_and(|source| source.kept == Kept::Project);
        workspace.documents.push(ModelDocument {
            key: part.key.clone(),
            name: part.name.clone(),
            card: part.card.clone(),
            library: part.library.clone(),
            source_name: part.source_name.clone(),
            path: part.path.clone(),
            subcircuit: part.form == PartForm::Subcircuit,
            read_only: !owned,
            new: false,
            saved: text.clone(),
            text: TextSnapshot::from(text),
            undo: Vec::new(),
            redo: Vec::new(),
            editing: None,
            table: TableState::default(),
        });
    }
    workspace.front = Some(part.key.clone());
}

/// Open a new model of `spice_type` named `name`, every parameter at the
/// engine's default.
pub fn open_new_card(workspace: &mut super::ModelsWorkspace, name: &str, spice_type: &str) {
    let key = format!("new\u{1f}{name}");
    let text = format!(".model {name} {spice_type}()");
    workspace.documents.push(ModelDocument {
        key: key.clone(),
        name: name.to_owned(),
        card: name.to_owned(),
        library: None,
        source_name: "this project".to_owned(),
        path: None,
        subcircuit: false,
        read_only: false,
        new: true,
        saved: String::new(),
        text: TextSnapshot::from(text),
        undo: Vec::new(),
        redo: Vec::new(),
        editing: None,
        table: TableState::default(),
    });
    workspace.front = Some(key);
}

/// Ask for a new model's name and type.
pub(super) fn open_new(workspace: &mut super::ModelsWorkspace) {
    workspace.adding = None;
    workspace.creating = Some(super::files::NewModel::default());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorAction {
    Undo,
    Redo,
    Save,
    Copy,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, _catalog: &Catalog, key: &str) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(document) = cx.state.workspace.document_mut(key) else {
        return;
    };
    let text = document.text.to_string();
    let read = card::read_card(&text, document.subcircuit);
    let rows = card::parameter_rows(&read, document.subcircuit);
    let kind_line = card_kind_line(document, &read);
    let report = report(document, &read);
    let actions: &[EditorAction] = if document.read_only {
        &[EditorAction::Copy]
    } else {
        &[EditorAction::Undo, EditorAction::Redo, EditorAction::Save]
    };
    let mut asked = None;
    let (undo, redo, dirty) = (
        !document.undo.is_empty(),
        !document.redo.is_empty(),
        document.dirty() || document.new,
    );
    PageBar::new()
        .title(document.name.clone())
        .count(kind_line)
        .report(report.0, report.1)
        .show(ui, |ui| {
            bar_actions(
                ui,
                "workbench.models.editor.bar",
                actions,
                |ui, action, place: ActionPlace| {
                    let (label, refusal) = match action {
                        EditorAction::Undo => ("Undo", (!undo).then_some("Nothing to undo.")),
                        EditorAction::Redo => ("Redo", (!redo).then_some("Nothing to redo.")),
                        EditorAction::Save => ("Save", (!dirty).then_some("No changes to save.")),
                        EditorAction::Copy => ("Edit a copy in this project", None),
                    };
                    if bar_button(ui, place, label, refusal).clicked() {
                        asked = Some(action);
                    }
                },
            );
        });
    let library = document
        .library
        .as_deref()
        .and_then(|name| cx.model.model_library_manager.get_library(name))
        .cloned();
    let body = ui.available_rect_before_wrap();
    ui.painter().rect_filled(body, 0.0, t.color.bg_panel);
    let curves_width = (body.width() * 0.42)
        .clamp(360.0, 760.0)
        .min(body.width() - 420.0)
        .max(0.0);
    let split = (body.right() - curves_width).round();
    let left = Rect::from_min_max(body.min, pos2(split, body.bottom()));
    let right = Rect::from_min_max(pos2(split + 1.0, body.top()), body.max);
    if curves_width > 0.0 {
        ui.painter().vline(
            split + 0.5,
            body.y_range(),
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    let messages = cx.wb.messages();
    let mut left_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(left)
            .id_salt(("model-editor-left", key)),
    );
    left_ui.set_clip_rect(left.intersect(ui.clip_rect()));
    left_ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(document) = cx.state.workspace.document_mut(key) else {
        return;
    };
    // The text, as tall as it needs up to two fifths of the page.
    let where_line = match (&document.path, document.new) {
        (_, true) => None,
        (Some(_), false) => Some(document.source_name.clone()),
        (None, false) => Some("Built into RSpice".to_owned()),
    };
    section_header(&mut left_ui, "Text", where_line.as_deref());
    let text_size = editor_font::text_size(left_ui.ctx());
    let line_height = editor_font::line_height(text_size);
    let lines = text.lines().count().max(1) as f32;
    let room = left_ui.available_height();
    let text_height =
        (lines * line_height + 16.0).clamp(4.0 * line_height, (room * 0.42).max(4.0 * line_height));
    let marks = read
        .problems
        .iter()
        .map(|problem| SourceMark {
            line: problem.line,
            columns: problem.columns.clone(),
            severity: rspice_vocabulary::diagnostics::DiagnosticSeverity::Error,
        })
        .collect::<Vec<_>>();
    let problem_lines = read
        .problems
        .iter()
        .map(|problem| problem.line)
        .collect::<Vec<_>>();
    let edited = std::collections::HashSet::new();
    let font = theme::mono(text_size, FontWeight::Regular);
    let c = t.color;
    let accessible = format!("Text of {}", document.name);
    let style = VirtualEditorStyle {
        accessible_label: &accessible,
        messages,
        font: font.clone(),
        line_height,
        gutter_width: editor_font::gutter_width(text_size),
        code_left_padding: 8.0,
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
        edited_lines: &edited,
        cross_probe_line: None,
        marks: &marks,
        marks_outdated: false,
        occurrences: &[],
    };
    let text_rect = Rect::from_min_size(
        left_ui.next_widget_position(),
        vec2(left.width(), text_height),
    );
    let mut snapshot = document.text.clone();
    let output = left_ui
        .scope_builder(UiBuilder::new().max_rect(text_rect), |ui| {
            ui.set_min_size(text_rect.size());
            show_virtual_text_editor(
                ui,
                egui::Id::new(("workbench.models.editor.text", key)),
                &mut snapshot,
                !document.read_only,
                EditorSyntax::Spice,
                None,
                &style,
                |ui: &Ui, row: &rspice_app_workbench::workbench::text_editor::virtual_text_editor::LayoutRow<'_>, font: FontId| {
                    let line = row.line();
                    let _ = ui;
                    row.shown_part(&line, card_job(&line, font, &c))
                },
                |line| problem_lines.contains(&line).then_some(Problem::Failure),
                |_| None,
            )
        })
        .inner;
    if output.changed {
        let before = document.text.to_string();
        document.undo.push(before);
        document.redo.clear();
        document.text = snapshot;
    }
    left_ui.painter().hline(
        left.x_range(),
        text_rect.bottom() + 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    left_ui.add_space(1.0);
    // The parameters, every one the device reads, in step with the text.
    let set = rows.iter().filter(|row| row.written.is_some()).count();
    let left_out = rows.len() - set;
    let meta = if document.subcircuit {
        format!("{set} parameters")
    } else {
        format!("{set} set \u{b7} {left_out} at their defaults")
    };
    section_header(&mut left_ui, "Parameters", Some(&meta));
    let editor = match document.editing.as_mut() {
        Some((row, typed, focus)) if !document.read_only => {
            let opened = CellEditor {
                row: *row,
                column: 1,
                text: typed,
                focus: *focus,
            };
            *focus = false;
            Some(opened)
        }
        _ => None,
    };
    let response = super::detail::parameter_table(&mut left_ui, &rows, &mut document.table, editor);
    if let Some((row, 1)) = response.edit
        && !document.read_only
        && let Some(parameter) = rows.get(row)
    {
        let typed = parameter
            .value
            .clone()
            .or_else(|| parameter.default.clone())
            .unwrap_or_default();
        document.editing = Some((row, typed, true));
    }
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some((row, typed, _)) = document.editing.take()
                && let Some(parameter) = rows.get(row)
            {
                let text = document.text.to_string();
                let changed = set_parameter(&text, parameter, typed.trim());
                if changed != text {
                    document.replace(changed);
                }
            }
        }
        Some(EditOutcome::Cancel) => document.editing = None,
        None => {}
    }
    // The curves, from the text as it stands.
    let now = document.text.to_string();
    let name = document.card.clone();
    let subcircuit = document.subcircuit;
    let spice_type = read.spice_type.clone();
    if curves_width > 0.0 {
        let mut right_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(right)
                .id_salt(("model-editor-right", key)),
        );
        right_ui.set_clip_rect(right.intersect(ui.clip_rect()));
        if let Some(problem) = read.problems.first() {
            crate::workbench::design_system::empty_state(
                &mut right_ui,
                crate::workbench::design_system::WorkbenchIcon::Results,
                "No curves while the text has a problem",
                &format!("They come back once line {} reads.", problem.line + 1),
            );
        } else {
            super::super::model_curves::show_text_curves(
                &mut right_ui,
                library.as_ref(),
                &name,
                if subcircuit {
                    LibraryPartKind::Subcircuit
                } else {
                    LibraryPartKind::Model
                },
                spice_type.as_deref(),
                &now,
                &mut cx.state.model_curves,
            );
        }
    }
    ui.allocate_rect(body, egui::Sense::hover());
    let Some(document) = cx.state.workspace.document_mut(key) else {
        return;
    };
    match asked {
        Some(EditorAction::Undo) => {
            if let Some(text) = document.undo.pop() {
                document.redo.push(document.text.to_string());
                document.text = TextSnapshot::from(text);
            }
        }
        Some(EditorAction::Redo) => {
            if let Some(text) = document.redo.pop() {
                document.undo.push(document.text.to_string());
                document.text = TextSnapshot::from(text);
            }
        }
        Some(EditorAction::Save) => {
            document.saved = document.text.to_string();
            document.new = false;
        }
        Some(EditorAction::Copy) => {
            document.read_only = false;
            document.new = true;
            document.source_name = "this project".to_owned();
        }
        None => {}
    }
}

/// The line after the document's name: what the model is.
fn card_kind_line(document: &ModelDocument, read: &card::ReadCard) -> String {
    if document.subcircuit {
        return "Subcircuit".to_owned();
    }
    read.spice_type
        .as_deref()
        .and_then(|kind| card::reference(kind, read.level))
        .map_or_else(
            || {
                read.spice_type
                    .clone()
                    .unwrap_or_else(|| "Model".to_owned())
            },
            |reference| reference.label.to_owned(),
        )
}

/// What the bar reports at its right end: a problem first, then whether
/// the text is saved.
fn report(document: &ModelDocument, read: &card::ReadCard) -> (String, Option<Problem>) {
    if let Some(problem) = read.problems.first() {
        let more = match read.problems.len() {
            1 => String::new(),
            2 => " The text has one more problem.".to_owned(),
            count => format!(" The text has {} more problems.", count - 1),
        };
        return (
            format!("Line {}: {}{more}", problem.line + 1, problem.message),
            Some(Problem::Failure),
        );
    }
    if document.read_only {
        return ("Read-only".to_owned(), None);
    }
    if document.new {
        return ("Not saved yet".to_owned(), None);
    }
    if document.dirty() {
        ("Unsaved changes".to_owned(), None)
    } else {
        ("Saved".to_owned(), None)
    }
}

/// `text` with `parameter` set to `value`: where the card writes it, in
/// place; where it does not, added to the card's last line.
fn set_parameter(text: &str, parameter: &ParameterRow, value: &str) -> String {
    let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
    if let Some(written) = &parameter.written {
        if let Some(line) = lines.get_mut(written.line) {
            let start = written.columns.start.min(line.len());
            let end = written.columns.end.min(line.len());
            let name = line[start..end]
                .split('=')
                .next()
                .unwrap_or(&parameter.name)
                .trim_end()
                .to_owned();
            if value.is_empty() {
                line.replace_range(start..end, "");
            } else {
                line.replace_range(start..end, &format!("{name}={value}"));
            }
        }
        return lines.join("\n");
    }
    if value.is_empty() {
        return text.to_owned();
    }
    let Some(last) = lines.last_mut() else {
        return text.to_owned();
    };
    let addition = format!("{}={value}", parameter.name);
    match last.rfind(')') {
        Some(close) => {
            let before = last[..close].trim_end();
            let gap = if before.ends_with('(') { "" } else { " " };
            *last = format!("{before}{gap}{addition}{}", &last[close..]);
        }
        None => last.push_str(&format!(" {addition}")),
    }
    lines.join("\n")
}

/// One line of a part's text, coloured: its dot word, its parameters'
/// names, their values and its comments each in their own ink.
pub(crate) fn card_job(line: &str, font: FontId, c: &Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let put = |job: &mut LayoutJob, text: &str, color| {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color,
                ..Default::default()
            },
        );
    };
    let trimmed = line.trim_start();
    if trimmed.starts_with('*') {
        put(&mut job, line, c.text_faint);
        return job;
    }
    let (code, comment) = match line.find(';') {
        Some(at) => (&line[..at], &line[at..]),
        None => (line, ""),
    };
    let mut rest = code;
    let mut first = true;
    while !rest.is_empty() {
        let space = rest.len() - rest.trim_start().len();
        if space > 0 {
            put(&mut job, &rest[..space], c.text);
            rest = &rest[space..];
            continue;
        }
        let end = rest
            .find(|ch: char| ch.is_whitespace() || ch == '(' || ch == ')')
            .map_or(rest.len(), |at| at.max(1));
        let word = &rest[..end];
        if first && (word.starts_with('.') || word == "+") {
            put(
                &mut job,
                word,
                if word == "+" { c.text_faint } else { c.accent },
            );
        } else if word == "(" || word == ")" {
            put(&mut job, word, c.text_faint);
        } else if let Some(equals) = word.find('=') {
            put(&mut job, &word[..equals], c.text_dim);
            put(&mut job, "=", c.text_faint);
            put(&mut job, &word[equals + 1..], c.text);
        } else {
            put(&mut job, word, c.text);
        }
        first = false;
        rest = &rest[end..];
    }
    if !comment.is_empty() {
        put(&mut job, comment, c.text_faint);
    }
    if job.text.is_empty() {
        put(&mut job, "", c.text);
    }
    job
}
