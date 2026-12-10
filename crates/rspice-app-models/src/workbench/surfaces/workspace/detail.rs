//! The right of the parts page: the part in hand, or, with none, the file
//! the navigator chose, or the project's model files in lookup order.

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Layout, Rect, RichText, ScrollArea, Sense, Stroke, Ui, UiBuilder, pos2, vec2};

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

/// The head of the pane: a name, the line under it, and its commands, on a
/// band of the panel's second tone ruled off from the facts under it.
fn head(ui: &mut Ui, name: &str, mono: bool, line: &str, commands: impl FnOnce(&mut Ui)) {
    let t = Tokens::get(ui.ctx());
    let pad = inset(ui);
    // One row tall, as the page's bars are, so the bar over the parts and
    // the head beside it stand one height; its commands at the compact
    // height those bars give their controls.
    let height = rspice_ui_kit::widgets::compact_page_bar_height(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel_2);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    let inner = Rect::from_min_max(
        pos2(rect.left() + pad, rect.top()),
        pos2(rect.right() - pad, rect.bottom() - 1.0),
    );
    // The commands first, from the right, so the name and what it is give
    // way to them and never run under them.
    let mut end = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
    );
    end.spacing_mut().item_spacing.x = rspice_ui_kit::widgets::PAGE_BAR_GAP;
    end.spacing_mut().interact_size.y = crate::ui::widgets::compact_height(&t.metrics);
    commands(&mut end);
    let used = end.min_rect().width();
    let words = Rect::from_min_max(
        inner.min,
        pos2(
            (inner.right() - used - rspice_ui_kit::widgets::PAGE_BAR_GAP).max(inner.left()),
            inner.bottom(),
        ),
    );
    let mut job = LayoutJob::default();
    let mut put = |text: &str, font: egui::FontId, color| {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: font,
                color,
                valign: Align::Center,
                ..Default::default()
            },
        );
    };
    let name_font = if mono {
        theme::mono(tokens::FS_3, FontWeight::SemiBold)
    } else {
        theme::sans(tokens::FS_3, FontWeight::SemiBold)
    };
    put(name, name_font, t.color.text);
    if !line.is_empty() {
        put(
            "  \u{b7}  ",
            theme::sans(tokens::FS_1, FontWeight::Regular),
            t.color.text_faint,
        );
        put(
            line,
            theme::sans(tokens::FS_1, FontWeight::Regular),
            t.color.text_dim,
        );
    }
    let mut text = ui.new_child(
        UiBuilder::new()
            .max_rect(words)
            .layout(Layout::left_to_right(Align::Center)),
    );
    text.set_clip_rect(words.intersect(ui.clip_rect()));
    text.add(egui::Label::new(job).truncate());
    ui.add_space(4.0);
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
    // The part's own edit, waiting with changes not saved: Edit picks it
    // up where it was left.
    let waiting = cx
        .state
        .workspace
        .editing
        .as_ref()
        .is_some_and(|edit| edit.key == part.key && edit.unsaved());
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
        let edit_label = if project_owned || waiting {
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
    if waiting {
        facts.push(Fact::new("Changes", "Not saved yet"));
    }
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
    // A part that takes no parameters has no Parameters view.
    let views: &[DetailTab] = if parameters.is_empty() {
        &[DetailTab::Curves, DetailTab::Text]
    } else {
        &[DetailTab::Curves, DetailTab::Parameters, DetailTab::Text]
    };
    if !views.contains(&cx.state.workspace.tab) {
        cx.state.workspace.tab = DetailTab::Curves;
    }
    let tabs = views
        .iter()
        .map(|view| match view {
            DetailTab::Curves => StripTab::new("Curves"),
            DetailTab::Parameters => StripTab::new("Parameters").count(set),
            DetailTab::Text => StripTab::new("Text"),
        })
        .collect::<Vec<_>>();
    let current = views
        .iter()
        .position(|view| *view == cx.state.workspace.tab)
        .unwrap_or(0);
    let asked = DockStrip::new("workbench.models.detail.tabs", "Part pages", &tabs)
        .current(current, true)
        .show(ui)
        .tab;
    if let Some(tab) = asked.and_then(|tab| views.get(tab)) {
        cx.state.workspace.tab = *tab;
    }
    let body = ui.available_rect_before_wrap();
    ui.painter().rect_filled(body, 0.0, t.color.bg_app);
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
            parameter_table(
                ui,
                &parameters,
                &mut cx.state.workspace.parameters,
                None,
                part.form == PartForm::Subcircuit,
            );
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
        super::editor::open_part(&mut cx.state.workspace, catalog, part, !project_owned);
    }
}

/// A part's parameters, grouped by what they govern. A value the card sets
/// stands bright and semibold by its bright name; a parameter left at the
/// engine's default has its name in the secondary text and a faint dash
/// for its value. Meanings and units stand a step back, defaults fainter.
/// A subcircuit's parameters are its names and the values it gives them.
pub(super) fn parameter_table(
    ui: &mut Ui,
    rows: &[card::ParameterRow],
    state: &mut crate::ui::widgets::table::TableState,
    editor: Option<crate::ui::widgets::table::CellEditor<'_>>,
    subcircuit: bool,
) -> crate::ui::widgets::table::TableResponse {
    let device_columns = [
        Column::name("Parameter", 84.0),
        Column::number("Value", 84.0),
        Column::number("Default", 76.0),
        Column::words("Unit", 56.0),
        Column::reading("Meaning", 160.0),
    ];
    let subcircuit_columns = [
        Column::name("Parameter", 120.0),
        Column::reading("Value", 160.0),
    ];
    let columns: &[Column] = if subcircuit {
        &subcircuit_columns
    } else {
        &device_columns
    };
    let mut groups = Vec::new();
    let mut last = None;
    for (index, row) in rows.iter().enumerate() {
        if last != Some(row.governs) {
            last = Some(row.governs);
            groups.push(Group::new(row.governs.label(), index));
        }
    }
    // One group says nothing the section's band does not.
    if groups.len() == 1 {
        groups.clear();
    }
    let keys = rows
        .iter()
        .map(|row| RowKey::Text(row.name.clone()))
        .collect::<Vec<_>>();
    DataTable::new("workbench.models.parameters", columns, rows.len())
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
            let set = row.written.is_some();
            let mut name = Cell::code(&row.name);
            if !set {
                name = name.secondary();
            }
            let mut value = match &row.value {
                Some(value) if subcircuit => Cell::code(value).strong(),
                Some(value) => Cell::quantity(value).strong(),
                None => Cell::absent(),
            };
            if let Some(problem) = &row.problem {
                value = value.marked(Problem::Failure).hint(problem.clone());
            }
            if row.unread {
                name = name.marked(Problem::Warning);
            }
            if subcircuit {
                return vec![name, value.editable()];
            }
            vec![
                name,
                value.editable(),
                row.default
                    .as_deref()
                    .map_or_else(Cell::absent, Cell::faint),
                if row.unit.is_empty() {
                    Cell::empty()
                } else {
                    Cell::text(&row.unit).secondary()
                },
                if row.meaning.is_empty() {
                    Cell::empty()
                } else {
                    Cell::text(&row.meaning).secondary()
                },
            ]
        })
}

/// A part's text as its file writes it, numbered from its first line, set
/// at the text editor's size and line pitch so it reads as the editor will.
fn card_text(ui: &mut Ui, text: &str, first_line: usize) {
    use rspice_app_workbench::workbench::text_editor::editor_font;
    let t = Tokens::get(ui.ctx());
    let body = ui.available_rect_before_wrap();
    ui.painter().rect_filled(body, 0.0, t.color.bg_inset);
    let size = editor_font::text_size(ui.ctx());
    let pitch = editor_font::line_height(size);
    let gutter = editor_font::gutter_width(size);
    let font = theme::mono(size, FontWeight::Regular);
    ScrollArea::both()
        .id_salt("workbench.models.detail.text")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(6.0);
            for (at, line) in text.lines().enumerate() {
                let galley =
                    ui.painter()
                        .layout_job(super::editor::card_job(line, font.clone(), &t.color));
                let (rect, row) = ui.allocate_exact_size(
                    vec2(gutter + 8.0 + galley.size().x + 12.0, pitch),
                    egui::Sense::hover(),
                );
                row.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, line));
                ui.painter().text(
                    egui::pos2(rect.left() + gutter - 10.0, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    (first_line + at + 1).to_string(),
                    font.clone(),
                    t.color.text_faint,
                );
                ui.painter().galley(
                    egui::pos2(
                        rect.left() + gutter + 8.0,
                        rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    t.color.text,
                );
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
        let t = Tokens::get(ui.ctx());
        ui.painter()
            .rect_filled(ui.available_rect_before_wrap(), 0.0, t.color.bg_app);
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
                            Cell::code(section.reads.join(", ")).secondary()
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
            crate::workbench::models::ModelsFeature::add_model_files(cx);
        }
        return;
    }
    let t = Tokens::get(ui.ctx());
    let pad = inset(ui);
    head(ui, "Model files", false, "", |_| {});
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: pad as i8,
            right: pad as i8,
            top: 4,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(
                    "A run looks each model name up in this order and reads the first copy it \
                     finds, so a file higher in the list wins over the RSpice library.",
                )
                .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                .color(t.color.text_dim),
            );
        });
    ui.painter()
        .rect_filled(ui.available_rect_before_wrap(), 0.0, t.color.bg_app);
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
                )
                .secondary(),
                name,
                Cell::text(match source.kept {
                    Kept::Project => "In the project",
                    Kept::Copied => "Copied",
                    Kept::Linked => "Linked",
                    Kept::Library => "Built in",
                })
                .secondary(),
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
