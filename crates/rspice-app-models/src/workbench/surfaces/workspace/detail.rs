//! The right of the parts page: the part in hand, or, with none, the file
//! the navigator chose, or the project's model files in lookup order.

use egui::{Align, Layout, RichText, ScrollArea, Ui, vec2};

use crate::state::model_library::LibraryPartKind;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable, Group, RowKey};
use crate::ui::widgets::{Button, DockStrip, Problem, StripTab};
use crate::workbench::design_system::{
    Fact, WorkbenchIcon, empty_state_with_actions, fact_rows, panel_inset, section_header,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::DetailTab;
use super::card;
use super::catalog::{Catalog, FileStatus, Kept, PartForm, PartRow, SourceKey, SourceRow};

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let selected = cx
        .state
        .workspace
        .selected
        .as_deref()
        .and_then(|key| catalog.part(key))
        .cloned();
    if let Some(part) = selected {
        part_detail(ui, cx, catalog, &part);
        return;
    }
    match cx.state.workspace.scope.clone() {
        key @ (SourceKey::File(_) | SourceKey::RSpiceLibrary) => {
            if let Some(source) = catalog.source(&key) {
                file_detail(ui, cx, catalog, source);
            }
        }
        _ => model_files(ui, cx, catalog),
    }
}

/// A block's inset from the pane's edges.
fn inset(ui: &Ui) -> f32 {
    panel_inset(ui).max(12.0)
}

/// The head of the pane: a name, the line under it, and its commands.
fn head(ui: &mut Ui, name: &str, mono: bool, line: &str, commands: impl FnOnce(&mut Ui)) {
    let t = Tokens::get(ui.ctx());
    let pad = inset(ui);
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: pad as i8,
            right: pad as i8,
            top: 12,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            ui.horizontal(|ui| {
                let font = if mono {
                    theme::mono(tokens::FS_4, FontWeight::SemiBold)
                } else {
                    theme::sans(tokens::FS_4, FontWeight::SemiBold)
                };
                ui.label(RichText::new(name).font(font).color(t.color.text));
                ui.with_layout(Layout::right_to_left(Align::Center), commands);
            });
            ui.label(
                RichText::new(line)
                    .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                    .color(t.color.text_dim),
            );
        });
}

/// `path` as a reader writes it, without the `\\?\` a canonical Windows
/// path carries.
pub(super) fn shown_path(path: &std::path::Path) -> String {
    let shown = path.display().to_string();
    shown
        .strip_prefix(r"\\?\")
        .map_or_else(|| shown.clone(), str::to_owned)
}

/// Where a part is written, as a reader says it: its file and line.
fn written_at(part: &PartRow) -> String {
    match (&part.source, part.line) {
        (SourceKey::RSpiceLibrary, _) => "Built into RSpice".to_owned(),
        (_, Some(line)) => format!("{}, line {}", part.source_name, line + 1),
        _ => part.source_name.clone(),
    }
}

fn part_detail(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog, part: &PartRow) {
    let t = Tokens::get(ui.ctx());
    let library = part
        .library
        .as_deref()
        .and_then(|name| cx.model.model_library_manager.get_library(name))
        .cloned();
    let project_owned = catalog
        .source(&part.source)
        .is_some_and(|source| source.kept == Kept::Project);
    let mut place = false;
    let mut edit = false;
    let placement = library
        .as_ref()
        .map(|library| crate::state::part_placement::plan_library_placement(library, &part.name));
    let runs_from = catalog
        .parts
        .iter()
        .find(|other| other.runs && other.name.eq_ignore_ascii_case(&part.name))
        .map(|other| other.source_name.clone());
    let line = match part.bins {
        1 => format!("{} \u{b7} {}", part.kind, written_at(part)),
        bins => format!(
            "{} \u{b7} {bins} size bins \u{b7} {}",
            part.kind,
            written_at(part)
        ),
    };
    head(ui, &part.name, true, &line, |ui| {
        let edit_label = if project_owned {
            "Edit"
        } else {
            "Edit a copy in this project"
        };
        edit = Button::new(edit_label).show(ui).clicked();
        let refusal = match &placement {
            _ if !part.runs => Some(format!(
                "A run reads the copy in {}, so the design places that one.",
                runs_from.as_deref().unwrap_or("a file read earlier")
            )),
            Some(Ok(_)) => None,
            Some(Err(why)) => Some(why.clone()),
            None => {
                Some("A bare device is placed from the Design workspace's part picker.".to_owned())
            }
        };
        place = Button::new("Place")
            .accent()
            .unavailable(refusal)
            .show(ui)
            .clicked();
    });
    let mut facts = Vec::new();
    let path = part.path.as_deref().map(shown_path);
    if let Some(path) = path.as_deref() {
        facts.push(Fact::path("File", path));
    }
    let section;
    if let Some(name) = part.section.as_deref() {
        section = name.to_owned();
        facts.push(Fact::new("Section", &section));
    }
    let used = if part.used_by.is_empty() {
        "Nothing in this design".to_owned()
    } else {
        part.used_by.join(", ")
    };
    facts.push(Fact::new("Used by", &used));
    let also = if part.also_in.is_empty() {
        None
    } else if part.runs {
        Some(format!(
            "{}, read later, so a run uses this copy",
            part.also_in.join(", ")
        ))
    } else {
        Some(format!(
            "{}, read first, so a run uses that copy and not this one",
            runs_from.as_deref().unwrap_or("another file")
        ))
    };
    if let Some(also) = also.as_deref() {
        let fact = Fact::new("Also in", also);
        facts.push(if part.runs {
            fact
        } else {
            fact.problem(Problem::Warning)
        });
    }
    if !part.description.is_empty() && part.form == PartForm::Subcircuit {
        facts.push(Fact::new("Description", &part.description));
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        fact_rows(ui, &facts);
    });
    ui.add_space(10.0);
    let parameters = match &part.text {
        Some(text) => card::parameter_rows(
            &card::read_card(text, part.form == PartForm::Subcircuit),
            part.form == PartForm::Subcircuit,
        ),
        None => Vec::new(),
    };
    let set = parameters
        .iter()
        .filter(|row| row.written.is_some())
        .count();
    let tabs = [
        StripTab::new("Curves"),
        StripTab::new("Parameters").count(set),
        StripTab::new("Text"),
    ];
    let current = match cx.state.workspace.tab {
        DetailTab::Curves => 0,
        DetailTab::Parameters => 1,
        DetailTab::Text => 2,
    };
    let asked = DockStrip::new("workbench.models.detail.tabs", "Part pages", &tabs)
        .current(current, true)
        .show(ui)
        .tab;
    if let Some(tab) = asked {
        cx.state.workspace.tab = [DetailTab::Curves, DetailTab::Parameters, DetailTab::Text][tab];
    }
    let body = ui.available_rect_before_wrap();
    ui.painter().rect_filled(body, 0.0, t.color.bg_panel);
    match cx.state.workspace.tab {
        DetailTab::Curves => {
            let kind = if part.form == PartForm::Subcircuit {
                LibraryPartKind::Subcircuit
            } else {
                LibraryPartKind::Model
            };
            let library = library.unwrap_or_else(|| {
                crate::state::model_library::ModelLibrary::new("RSpice library")
            });
            super::super::model_curves::show_part_curves(
                ui,
                &library,
                &part.card,
                kind,
                &mut cx.state.model_curves,
            );
        }
        DetailTab::Parameters => {
            parameter_table(ui, &parameters, &mut cx.state.workspace.parameters, None);
        }
        DetailTab::Text => {
            let text = part.text.clone().unwrap_or_default();
            card_text(ui, &text, part.line.unwrap_or(0));
        }
    }
    if place && let Some(Ok(placement)) = placement {
        cx.wb
            .outbox
            .push(crate::workbench::framework::requests::ArmPartPlacement(
                placement,
            ));
        rspice_schematic_editor::view::canvas::request_focus(ui.ctx());
    }
    if edit {
        super::editor::open_part(&mut cx.state.workspace, catalog, part);
    }
}

/// A part's parameters, grouped by what they govern: what the card sets,
/// then what it leaves at the engine's default.
pub(super) fn parameter_table(
    ui: &mut Ui,
    rows: &[card::ParameterRow],
    state: &mut crate::ui::widgets::table::TableState,
    editor: Option<crate::ui::widgets::table::CellEditor<'_>>,
) -> crate::ui::widgets::table::TableResponse {
    let columns = [
        Column::name("Parameter", 84.0),
        Column::number("Value", 84.0),
        Column::number("Default", 76.0),
        Column::words("Unit", 44.0),
        Column::reading("Meaning", 160.0),
    ];
    let mut groups = Vec::new();
    let mut last = None;
    for (index, row) in rows.iter().enumerate() {
        if last != Some(row.governs) {
            last = Some(row.governs);
            groups.push(Group::new(row.governs.label(), index));
        }
    }
    let keys = rows
        .iter()
        .map(|row| RowKey::Text(row.name.clone()))
        .collect::<Vec<_>>();
    DataTable::new("workbench.models.parameters", &columns, rows.len())
        .state(state)
        .keys(&keys)
        .groups(&groups)
        .standard_rows()
        .editing(editor)
        .max_height(ui.available_height())
        .show(ui, |index| {
            let Some(row) = rows.get(index) else {
                return Vec::new();
            };
            let mut name = Cell::code(&row.name);
            let mut value = match &row.value {
                Some(value) => Cell::quantity(value),
                None => Cell::absent(),
            };
            if let Some(problem) = &row.problem {
                value = value.marked(Problem::Failure).hint(problem.clone());
            }
            if row.unread {
                name = name.marked(Problem::Warning);
            }
            if row.written.is_none() {
                name = name.dimmed();
            }
            vec![
                name,
                value.editable(),
                row.default
                    .as_deref()
                    .map_or_else(Cell::absent, Cell::faint),
                if row.unit.is_empty() {
                    Cell::absent()
                } else {
                    Cell::faint(&row.unit)
                },
                if row.meaning.is_empty() {
                    Cell::absent()
                } else if row.written.is_none() {
                    Cell::text(&row.meaning).dimmed()
                } else {
                    Cell::text(&row.meaning)
                },
            ]
        })
}

/// A part's text as its file writes it, numbered from its first line.
fn card_text(ui: &mut Ui, text: &str, first_line: usize) {
    let t = Tokens::get(ui.ctx());
    let body = ui.available_rect_before_wrap();
    ui.painter().rect_filled(body, 0.0, t.color.bg_inset);
    let font = theme::mono(tokens::FS_1, FontWeight::Regular);
    let gutter = 8.0 * 7.0;
    ScrollArea::both()
        .id_salt("workbench.models.detail.text")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(6.0);
            for (at, line) in text.lines().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(gutter, 18.0), egui::Sense::hover());
                    ui.painter().text(
                        rect.right_center() - vec2(12.0, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        (first_line + at + 1).to_string(),
                        font.clone(),
                        t.color.text_faint,
                    );
                    ui.label(super::editor::card_job(line, font.clone(), &t.color));
                });
            }
        });
}

/// A model file the navigator chose: how the project keeps it, what it
/// holds and where a run reads it.
fn file_detail(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog, source: &SourceRow) {
    let mut remove = false;
    let mut reread = false;
    let library = source.key == SourceKey::RSpiceLibrary;
    let line = file_line(source, catalog);
    head(ui, &source.name, false, &line, |ui| {
        if !library {
            remove = Button::new("Remove\u{2026}").show(ui).clicked();
            match source.status {
                FileStatus::Missing => {
                    let _ = Button::new("Locate\u{2026}").accent().show(ui);
                }
                FileStatus::Changed => {
                    reread = Button::new("Read it again").accent().show(ui).clicked();
                }
                FileStatus::Found => {}
            }
        }
    });
    let path = source.path.as_deref().map(shown_path);
    let mut facts = Vec::new();
    let status = match source.status {
        FileStatus::Found => None,
        FileStatus::Changed => Some(
            "The file changed on disk since the project read it. Runs use what the project \
             read until it is read again.",
        ),
        FileStatus::Missing => {
            Some("No file is at this path. Runs cannot read its parts until it is found.")
        }
    };
    if let Some(path) = path.as_deref() {
        let fact = Fact::path("Path", path);
        facts.push(match source.status {
            FileStatus::Missing => fact.problem(Problem::Failure),
            _ => fact,
        });
    }
    if let Some(status) = status {
        facts.push(Fact::new("Status", status).problem(match source.status {
            FileStatus::Missing => Problem::Failure,
            _ => Problem::Warning,
        }));
    }
    if !source.about.is_empty() {
        facts.push(Fact::new("About", &source.about));
    }
    let includes = source.includes.join(", ");
    if !includes.is_empty() {
        facts.push(Fact::new("Includes", &includes));
    }
    let used = match source.used {
        0 => "No part of this design".to_owned(),
        1 => "1 part of this design".to_owned(),
        used => format!("{used} parts of this design"),
    };
    if !library {
        facts.push(Fact::new("Used by", &used));
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        fact_rows(ui, &facts);
    });
    ui.add_space(10.0);
    if !source.sections.is_empty() {
        let meta = source.sections.len().to_string();
        section_header(ui, "Sections", Some(&meta));
        let columns = [
            Column::name("Section", 120.0),
            Column::number("Parts", 52.0),
            Column::reading("Reads", 160.0),
        ];
        let rows = &source.sections;
        let mut state = crate::ui::widgets::table::TableState::default();
        DataTable::new("workbench.models.file.sections", &columns, rows.len())
            .state(&mut state)
            .standard_rows()
            .max_height(ui.available_height())
            .show(ui, |index| {
                rows.get(index).map_or_else(Vec::new, |section| {
                    let mut name = Cell::code(&section.name);
                    if section.read {
                        name = name.suffix("read by runs");
                    }
                    vec![
                        name,
                        match section.parts {
                            0 => Cell::absent(),
                            parts => Cell::number(parts.to_string()),
                        },
                        if section.reads.is_empty() {
                            Cell::empty()
                        } else {
                            Cell::faint(section.reads.join(", "))
                        },
                    ]
                })
            });
    }
    if remove && let SourceKey::File(name) = &source.key {
        cx.state.workspace.removing = Some(name.clone());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if reread && let SourceKey::File(name) = &source.key {
        crate::workbench::models::ModelsFeature::start_model_library_refresh(
            cx,
            ui.ctx(),
            name.clone(),
        );
    }
}

/// The line under a file's name: how the project keeps it, what it holds
/// and its place in the lookup order.
fn file_line(source: &SourceRow, catalog: &Catalog) -> String {
    let kept = match source.kept {
        Kept::Project => "Written in this project",
        Kept::Copied => "Copied into the project",
        Kept::Linked => "Linked where it is",
        Kept::Library => "Built into RSpice",
    };
    let parts = match source.parts {
        1 => "1 part".to_owned(),
        parts => format!("{parts} parts"),
    };
    let order = source.order.map(|order| {
        let last = catalog.sources.len();
        if order == last {
            "read last".to_owned()
        } else {
            format!("read {}", ordinal(order))
        }
    });
    match order {
        Some(order) => format!("{kept} \u{b7} {parts} \u{b7} {order}"),
        None => format!("{kept} \u{b7} {parts}"),
    }
}

fn ordinal(order: usize) -> &'static str {
    match order {
        1 => "first",
        2 => "second",
        3 => "third",
        4 => "fourth",
        5 => "fifth",
        6 => "sixth",
        7 => "seventh",
        8 => "eighth",
        _ => "later",
    }
}

/// The project's model files, first to last as a run reads them.
fn model_files(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let files = catalog
        .sources
        .iter()
        .filter(|source| source.key != SourceKey::RSpiceLibrary)
        .collect::<Vec<_>>();
    if files.is_empty() {
        let mut add = false;
        let pad = (ui.available_width() * 0.1).clamp(24.0, 96.0) as i8;
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(pad, 0))
            .show(ui, |ui| {
                empty_state_with_actions(
                    ui,
                    WorkbenchIcon::Models,
                    "No model files yet",
                    "The parts listed come with RSpice and run at SPICE's defaults. Add a \
                     vendor's or a foundry's model files to use their parts; they are read \
                     before RSpice's own.",
                    |ui| {
                        add = Button::new("Add model files\u{2026}")
                            .accent()
                            .show(ui)
                            .clicked();
                    },
                );
            });
        if add {
            cx.state.workspace.adding = Some(super::files::AddFiles::default());
        }
        return;
    }
    let t = Tokens::get(ui.ctx());
    let pad = inset(ui);
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: pad as i8,
            right: pad as i8,
            top: 12,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Model files")
                    .font(theme::sans(tokens::FS_4, FontWeight::SemiBold))
                    .color(t.color.text),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "A run looks each model name up in this order and reads the first copy it \
                     finds, so a file higher in the list wins over the RSpice library.",
                )
                .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                .color(t.color.text_dim),
            );
        });
    let columns = [
        Column::number("#", 28.0),
        Column::reading("File", 140.0),
        Column::words("Kept", 110.0),
        Column::number("Parts", 52.0),
        Column::number("Used", 48.0),
    ];
    let rows = &catalog.sources;
    let keys = rows
        .iter()
        .map(|source| RowKey::Text(source.name.clone()))
        .collect::<Vec<_>>();
    let response = DataTable::new("workbench.models.files", &columns, rows.len())
        .state(&mut cx.state.workspace.files_table)
        .keys(&keys)
        .standard_rows()
        .max_height(ui.available_height())
        .show(ui, |index| {
            let Some(source) = rows.get(index) else {
                return Vec::new();
            };
            let mut name = Cell::text(&source.name);
            match source.status {
                FileStatus::Found => {}
                FileStatus::Changed => name = name.state("changed on disk", Some(Problem::Warning)),
                FileStatus::Missing => name = name.state("missing", Some(Problem::Failure)),
            }
            vec![
                Cell::number(
                    source
                        .order
                        .map_or_else(String::new, |order| order.to_string()),
                ),
                name,
                Cell::text(match source.kept {
                    Kept::Project => "In the project",
                    Kept::Copied => "Copied",
                    Kept::Linked => "Linked",
                    Kept::Library => "Built in",
                }),
                Cell::number(source.parts.to_string()),
                match source.used {
                    0 => Cell::absent(),
                    used => Cell::number(used.to_string()),
                },
            ]
        });
    if let Some(row) = response.activate.or(response.clicked)
        && let Some(source) = rows.get(row)
    {
        cx.state.workspace.scope = source.key.clone();
        cx.state.workspace.selected = None;
        cx.state.workspace.table = Default::default();
    }
}
