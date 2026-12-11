//! The one model being edited, on the page in place of the parts: its text
//! over its parameters on the left, kept in step both ways, and its curves
//! on the right, drawn from the text as it stands. A pane is drawn only for
//! what there is: a subcircuit that takes no parameters is its text alone.

use std::path::PathBuf;

use egui::text::{LayoutJob, TextFormat};
use egui::{FontId, Rect, Ui, UiBuilder, pos2, vec2};

use crate::state::TextSnapshot;
use crate::state::model_library::LibraryPartKind;
use crate::ui::palette::Palette;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{CellEditor, EditOutcome, LineHeights, TableState};
use crate::ui::widgets::{ActionPlace, Button, PageBar, Problem, bar_actions, bar_button};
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
use super::{ModelsWorkspace, Switch};

/// The key a model written from nothing is held under: the catalog has no
/// row for it until it is saved.
const NEW_KEY: &str = "new\u{1f}";

/// A subcircuit with this many parameters or fewer states them on one fact
/// row over its text, not in a table of their own.
const FACT_ROW_PARAMETERS: usize = 3;

/// The model being edited.
#[derive(Debug, Clone)]
pub struct ModelEdit {
    /// The catalog key of the part it was opened from, or its own for a
    /// model written from nothing.
    pub key: String,
    pub name: String,
    /// The card its curves are drawn from: its own name, or its first size
    /// bin's.
    pub card: String,
    /// The library the part was read from.
    pub library: Option<String>,
    /// The file the model is written in, as the Text band names it; empty
    /// for a model written here until it is given a file.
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

impl ModelEdit {
    /// The text has changes not saved, or the model was never saved.
    pub fn unsaved(&self) -> bool {
        !self.read_only && (self.new || !self.text.equals_str(&self.saved))
    }

    /// Written here from nothing: the parts list has no row for it.
    pub fn is_from_scratch(&self) -> bool {
        self.key.starts_with(NEW_KEY)
    }

    fn replace(&mut self, text: String) {
        self.undo.push(self.text.to_string());
        self.redo.clear();
        self.text = TextSnapshot::from(text);
    }

    /// Make the model a copy in the project, not yet given a file.
    fn copy_into_project(&mut self) {
        self.read_only = false;
        self.new = true;
        self.source_name.clear();
        self.path = None;
    }

    /// The file the Text band names: the one the model is written in; for
    /// a model built into RSpice, that it is; nothing for a model written
    /// here and not yet given a file.
    fn file_shown(&self) -> Option<&str> {
        if self.new {
            None
        } else if self.path.is_some() {
            Some(&self.source_name)
        } else if self.read_only {
            Some("Built into RSpice")
        } else {
            None
        }
    }
}

/// `part` as it opens for editing: as a copy in this project when `copy`
/// and the project does not own it, else read-only where it does not.
fn edit_of(catalog: &Catalog, part: &PartRow, copy: bool) -> ModelEdit {
    let text = part.text.clone().unwrap_or_default();
    let owned = catalog
        .source(&part.source)
        .is_some_and(|source| source.kept == Kept::Project);
    let copied = copy && !owned;
    ModelEdit {
        key: part.key.clone(),
        name: part.name.clone(),
        card: part.card.clone(),
        library: part.library.clone(),
        source_name: if copied {
            String::new()
        } else {
            part.source_name.clone()
        },
        path: if copied { None } else { part.path.clone() },
        subcircuit: part.form == PartForm::Subcircuit,
        read_only: !owned && !copied,
        new: copied,
        saved: text.clone(),
        text: TextSnapshot::from(text),
        undo: Vec::new(),
        redo: Vec::new(),
        editing: None,
        table: TableState::default(),
    }
}

/// A new model `name` of `spice_type`, every parameter at the engine's
/// default.
fn new_card(name: &str, spice_type: &str) -> ModelEdit {
    ModelEdit {
        key: format!("{NEW_KEY}{name}"),
        name: name.to_owned(),
        card: name.to_owned(),
        library: None,
        source_name: String::new(),
        path: None,
        subcircuit: false,
        read_only: false,
        new: true,
        saved: String::new(),
        text: TextSnapshot::from(format!(".model {name} {spice_type}()")),
        undo: Vec::new(),
        redo: Vec::new(),
        editing: None,
        table: TableState::default(),
    }
}

/// Edit `part`: as a copy in this project when `copy`. Its own changes are
/// picked up where they were left; another model's changes not saved are
/// asked about first.
pub fn open_part(workspace: &mut ModelsWorkspace, catalog: &Catalog, part: &PartRow, copy: bool) {
    if let Some(held) = workspace.editing.as_mut()
        && held.key == part.key
    {
        if copy && held.read_only {
            held.copy_into_project();
        }
        workspace.editor_shown = true;
        return;
    }
    if workspace.editing.as_ref().is_some_and(ModelEdit::unsaved) {
        workspace.switching = Some(Switch::Part {
            key: part.key.clone(),
            copy,
        });
        return;
    }
    workspace.editing = Some(edit_of(catalog, part, copy));
    workspace.editor_shown = true;
}

/// Edit a new model `name` of `spice_type`, every parameter at the engine's
/// default; another model's changes not saved are asked about first.
pub fn open_new_card(workspace: &mut ModelsWorkspace, name: &str, spice_type: &str) {
    if workspace.editing.as_ref().is_some_and(ModelEdit::unsaved) {
        workspace.switching = Some(Switch::New {
            name: name.to_owned(),
            spice_type: spice_type.to_owned(),
        });
        return;
    }
    workspace.editing = Some(new_card(name, spice_type));
    workspace.editor_shown = true;
}

/// Go on to `switch` once the model being edited is saved or let go.
pub(super) fn go_on(workspace: &mut ModelsWorkspace, catalog: &Catalog, switch: Switch) {
    match switch {
        Switch::Part { key, copy } => match catalog.part(&key) {
            Some(part) => {
                workspace.editing = Some(edit_of(catalog, part, copy));
                workspace.editor_shown = true;
            }
            None => workspace.editor_shown = false,
        },
        Switch::New { name, spice_type } => {
            workspace.editing = Some(new_card(&name, &spice_type));
            workspace.editor_shown = true;
        }
        Switch::Parts => workspace.editor_shown = false,
    }
}

/// Ask for a new model's name and type.
pub(super) fn ask_new(workspace: &mut ModelsWorkspace) {
    workspace.creating = Some(super::files::NewModel::default());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorAction {
    Undo,
    Redo,
    Discard,
    Save,
    Copy,
}

/// What the left column holds under the text, as the model's parameters
/// need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lower {
    /// Nothing: a subcircuit that takes no parameters, or one whose few
    /// stand on the fact row over the text.
    Nothing,
    /// A table as tall as its rows: a subcircuit's parameters.
    Fitted,
    /// A table to the page's foot: every parameter a device reads.
    ToTheFoot,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, _catalog: &Catalog) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(edit) = cx.state.workspace.editing.as_ref() else {
        return;
    };
    let text = edit.text.to_string();
    let read = card::read_card(&text, edit.subcircuit);
    let rows = card::parameter_rows(&read, edit.subcircuit);
    let kind_line = card_kind_line(edit, &read);
    let (said, problem) = report(edit, &read);
    let actions: &[EditorAction] = if edit.read_only {
        &[EditorAction::Copy]
    } else {
        &[
            EditorAction::Undo,
            EditorAction::Redo,
            EditorAction::Discard,
            EditorAction::Save,
        ]
    };
    let (undo, redo, unsaved) = (!edit.undo.is_empty(), !edit.redo.is_empty(), edit.unsaved());
    let name = edit.name.clone();
    let subcircuit = edit.subcircuit;
    let mut asked = None;
    let mut back = false;
    PageBar::new()
        .compact()
        .report(said, problem)
        .show(ui, |ui| {
            back = Button::new("Parts").show(ui).clicked();
            crumb(ui, &name, &kind_line);
            bar_actions(
                ui,
                "workbench.models.editor.bar",
                actions,
                |ui, action, place: ActionPlace| {
                    let (label, refusal) = match action {
                        EditorAction::Undo => ("Undo", (!undo).then_some("Nothing to undo.")),
                        EditorAction::Redo => ("Redo", (!redo).then_some("Nothing to redo.")),
                        EditorAction::Discard => {
                            ("Discard", (!unsaved).then_some("No changes to discard."))
                        }
                        EditorAction::Save => ("Save", (!unsaved).then_some("No changes to save.")),
                        EditorAction::Copy => ("Edit a copy in this project", None),
                    };
                    if bar_button(ui, place, label, refusal).clicked() {
                        asked = Some(action);
                    }
                },
            );
        });
    // Escape turns back to the parts, once nothing else on the page holds
    // the keyboard: a first Escape in the text leaves the text.
    let workspace = &cx.state.workspace;
    if workspace.switching.is_none()
        && workspace.creating.is_none()
        && workspace.removing.is_none()
        && ui.ctx().memory(|memory| memory.focused().is_none())
        && ui.input(|input| input.key_pressed(egui::Key::Escape))
    {
        back = true;
    }
    let Some(edit) = cx.state.workspace.editing.as_ref() else {
        return;
    };
    let library = edit
        .library
        .as_deref()
        .and_then(|name| cx.model.model_library_manager.get_library(name))
        .cloned();
    let kind = if subcircuit {
        LibraryPartKind::Subcircuit
    } else {
        LibraryPartKind::Model
    };
    let card_name = edit.card.clone();
    let spice_type = read.spice_type.clone();
    // A part no bench draws, such as a subcircuit whose pins name no
    // op-amp, gives its text and parameters the whole page.
    let curves = !read.problems.is_empty()
        || super::super::model_curves::text_has_bench(
            library.as_ref(),
            &card_name,
            kind,
            spice_type.as_deref(),
            &text,
            &mut cx.state.model_curves,
        );
    let body = ui.available_rect_before_wrap();
    let curves_width = if curves {
        (body.width() * 0.42)
            .clamp(360.0, 760.0)
            .min(body.width() - 420.0)
            .max(0.0)
    } else {
        0.0
    };
    let split = (body.right() - curves_width).round();
    let left = Rect::from_min_max(body.min, pos2(split, body.bottom()));
    let right = Rect::from_min_max(pos2(split + 1.0, body.top()), body.max);
    ui.painter().rect_filled(left, 0.0, t.color.bg_app);
    if curves_width > 0.0 {
        ui.painter().rect_filled(right, 0.0, t.color.bg_panel);
        ui.painter().vline(
            split + 0.5,
            body.y_range(),
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    let lower = if !subcircuit {
        Lower::ToTheFoot
    } else if rows.len() > FACT_ROW_PARAMETERS {
        Lower::Fitted
    } else {
        Lower::Nothing
    };
    let messages = cx.wb.messages();
    let mut left_ui = ui.new_child(UiBuilder::new().max_rect(left).id_salt("model-editor-left"));
    left_ui.set_clip_rect(left.intersect(ui.clip_rect()));
    left_ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(edit) = cx.state.workspace.editing.as_mut() else {
        return;
    };
    if subcircuit && lower == Lower::Nothing && !rows.is_empty() {
        parameter_line(&mut left_ui, &rows);
    }
    let file = edit.file_shown().map(str::to_owned);
    section_header(&mut left_ui, "Text", file.as_deref());
    let text_size = editor_font::text_size(left_ui.ctx());
    let line_height = editor_font::line_height(text_size);
    let lines = text.lines().count().max(1) as f32;
    let room = left_ui.available_height();
    let heights = LineHeights::standard(&t);
    let fitted = rspice_ui_kit::panels::PANEL_SECTION_H
        + heights.head
        + rows.len() as f32 * heights.row
        + 1.0;
    let text_height = match lower {
        // The text as tall as its lines and one more, the line the reader
        // writes next, up to two fifths of the page; the table under it runs
        // to the page's foot.
        Lower::ToTheFoot => {
            ((lines + 1.0) * line_height + 16.0).min((room * 0.42).max(2.0 * line_height + 16.0))
        }
        Lower::Fitted => (room - fitted.min(room * 0.5)).max(4.0 * line_height),
        Lower::Nothing => room,
    };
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
    let accessible = format!("Text of {}", edit.name);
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
    let mut snapshot = edit.text.clone();
    let read_only = edit.read_only;
    // The text takes its box and the page goes on under it: the editor's
    // scroll area keeps a least height of its own, which under a short card
    // left empty ground between the box and the table.
    let mut text_ui = left_ui.new_child(UiBuilder::new().max_rect(text_rect));
    text_ui.set_clip_rect(text_rect.intersect(left_ui.clip_rect()));
    text_ui.set_min_size(text_rect.size());
    let output = show_virtual_text_editor(
        &mut text_ui,
        egui::Id::new(("workbench.models.editor.text", &edit.key)),
        &mut snapshot,
        !read_only,
        EditorSyntax::Spice,
        None,
        &style,
        |ui: &Ui,
         row: &rspice_app_workbench::workbench::text_editor::virtual_text_editor::LayoutRow<'_>,
         font: FontId| {
            let line = row.line();
            let _ = ui;
            row.shown_part(&line, card_job(&line, font, &c))
        },
        |line| problem_lines.contains(&line).then_some(Problem::Failure),
        |_| None,
    );
    left_ui.advance_cursor_after_rect(text_rect);
    if output.changed {
        let before = edit.text.to_string();
        edit.undo.push(before);
        edit.redo.clear();
        edit.text = snapshot;
    }
    if lower != Lower::Nothing {
        left_ui.painter().hline(
            left.x_range(),
            text_rect.bottom() + 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
        left_ui.add_space(1.0);
        let set = rows.iter().filter(|row| row.written.is_some()).count();
        let meta = if subcircuit {
            format!("{} parameters", rows.len())
        } else {
            format!("{set} set \u{b7} {} at their defaults", rows.len() - set)
        };
        section_header(&mut left_ui, "Parameters", Some(&meta));
        let editor = match edit.editing.as_mut() {
            Some((row, typed, focus)) if !edit.read_only => {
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
        let response = super::detail::parameter_table(
            &mut left_ui,
            &rows,
            &mut edit.table,
            editor,
            subcircuit,
        );
        if let Some((row, 1)) = response.edit
            && !edit.read_only
            && let Some(parameter) = rows.get(row)
        {
            let typed = parameter
                .value
                .clone()
                .or_else(|| parameter.default.clone())
                .unwrap_or_default();
            edit.editing = Some((row, typed, true));
        }
        match response.edited {
            Some(EditOutcome::Commit | EditOutcome::Left) => {
                if let Some((row, typed, _)) = edit.editing.take()
                    && let Some(parameter) = rows.get(row)
                {
                    let text = edit.text.to_string();
                    let changed = set_parameter(&text, parameter, typed.trim());
                    if changed != text {
                        edit.replace(changed);
                    }
                }
            }
            Some(EditOutcome::Cancel) => edit.editing = None,
            None => {}
        }
    }
    // The curves, from the text as it stands.
    let now = edit.text.to_string();
    if curves_width > 0.0 {
        let mut right_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(right)
                .id_salt("model-editor-right"),
        );
        right_ui.set_clip_rect(right.intersect(ui.clip_rect()));
        if let Some(problem) = read.problems.first() {
            crate::workbench::design_system::empty_state(
                &mut right_ui,
                crate::workbench::design_system::WorkbenchIcon::Results,
                "No curves while the text has a problem",
                &format!("Fix line {} and they come back.", problem.line + 1),
            );
        } else {
            super::super::model_curves::show_text_curves(
                &mut right_ui,
                library.as_ref(),
                &card_name,
                kind,
                spice_type.as_deref(),
                &now,
                &mut cx.state.model_curves,
            );
        }
    }
    ui.allocate_rect(body, egui::Sense::hover());
    let workspace = &mut cx.state.workspace;
    if back {
        workspace.show_parts();
    }
    let Some(edit) = workspace.editing.as_mut() else {
        return;
    };
    match asked {
        Some(EditorAction::Undo) => {
            if let Some(text) = edit.undo.pop() {
                edit.redo.push(edit.text.to_string());
                edit.text = TextSnapshot::from(text);
            }
        }
        Some(EditorAction::Redo) => {
            if let Some(text) = edit.redo.pop() {
                edit.undo.push(edit.text.to_string());
                edit.text = TextSnapshot::from(text);
            }
        }
        // A model never saved goes; one saved goes back to its saved text,
        // which Undo can still take back.
        Some(EditorAction::Discard) if edit.new => {
            workspace.editing = None;
            workspace.editor_shown = false;
        }
        Some(EditorAction::Discard) => {
            let saved = edit.saved.clone();
            edit.replace(saved);
        }
        Some(EditorAction::Save) => {
            edit.saved = edit.text.to_string();
            edit.new = false;
        }
        Some(EditorAction::Copy) => edit.copy_into_project(),
        None => {}
    }
}

/// The bar's path after Parts: the model's name, then what it is.
fn crumb(ui: &mut Ui, name: &str, kind: &str) {
    let t = Tokens::get(ui.ctx());
    let mut job = LayoutJob::default();
    let mut put = |text: &str, font: FontId, color| {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: font,
                color,
                valign: egui::Align::Center,
                ..Default::default()
            },
        );
    };
    put(
        "\u{203a}  ",
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_faint,
    );
    put(
        name,
        theme::mono(tokens::FS_1, FontWeight::SemiBold),
        t.color.text,
    );
    put(
        "  \u{b7}  ",
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_faint,
    );
    put(
        kind,
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_dim,
    );
    ui.add(egui::Label::new(job).selectable(false));
}

/// A subcircuit's few parameters on one fact row over its text: each name,
/// and the value it is given.
fn parameter_line(ui: &mut Ui, rows: &[ParameterRow]) {
    let t = Tokens::get(ui.ctx());
    let pad = rspice_ui_kit::panels::PANEL_INSET;
    let mut job = LayoutJob::default();
    let mut put = |text: &str, font: FontId, color| {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: font,
                color,
                valign: egui::Align::Center,
                ..Default::default()
            },
        );
    };
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            put(
                "     ",
                theme::mono(tokens::FS_1, FontWeight::Regular),
                t.color.text_faint,
            );
        }
        put(
            &row.name,
            theme::mono(tokens::FS_1, FontWeight::Regular),
            t.color.text_dim,
        );
        put(
            " = ",
            theme::mono(tokens::FS_1, FontWeight::Regular),
            t.color.text_faint,
        );
        put(
            row.value.as_deref().unwrap_or("\u{2014}"),
            theme::mono(tokens::FS_1, FontWeight::SemiBold),
            t.color.text,
        );
    }
    let height = rspice_ui_kit::widgets::compact_page_bar_height(ui);
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let label = ui.painter().layout_no_wrap(
        "Parameters".to_owned(),
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_dim,
    );
    let label_width = label.size().x;
    ui.painter().galley(
        pos2(rect.left() + pad, rect.center().y - label.size().y * 0.5),
        label,
        t.color.text_dim,
    );
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        pos2(
            rect.left() + pad + label_width + 16.0,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        t.color.text,
    );
}

/// What the model is, after its name on the bar.
fn card_kind_line(edit: &ModelEdit, read: &card::ReadCard) -> String {
    if edit.subcircuit {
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
fn report(edit: &ModelEdit, read: &card::ReadCard) -> (String, Option<Problem>) {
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
    if edit.read_only {
        return ("Read-only".to_owned(), None);
    }
    if edit.new {
        return ("Not saved yet".to_owned(), None);
    }
    if edit.unsaved() {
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
