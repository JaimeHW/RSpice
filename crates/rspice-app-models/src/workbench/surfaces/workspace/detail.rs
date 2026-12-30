//! The right of the parts page: the part in hand, or, with none, the file
//! the navigator chose, or, in a project with no model files, the way to
//! add some.

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Layout, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_ui_kit::arranged::Noted as _;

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
use rspice_ui_kit::panels::{fact_label_width, fact_row_wrapped_on};

use rspice_app_state::workbench::app_state::model::{ModelFileMark, ModelFileState};

use rspice_model_library::shipped::RSPICE_LIBRARY;

use super::DetailTab;
use super::card;
use super::catalog::{Catalog, DeviceClass, Kept, PartForm, PartRow, SourceKey, SourceRow};

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let selected = cx
        .state
        .workspace
        .selected
        .as_deref()
        .and_then(|key| catalog.part(key))
        // A model not saved yet is in no file whose page could show.
        .or_else(|| catalog.draft_in(&cx.state.workspace.scope))
        .cloned();
    if let Some(part) = selected {
        if part.is_undefined() {
            undefined_detail(ui, cx, &part);
        } else if let Some(model) = part.built_in_veriloga() {
            super::veriloga::show(ui, cx, &part, model);
        } else {
            part_detail(ui, cx, catalog, &part);
        }
        return;
    }
    match cx.state.workspace.scope.clone() {
        key @ (SourceKey::File(_) | SourceKey::RSpiceLibrary) => {
            if let Some(source) = catalog.source(&key) {
                file_detail(ui, cx, catalog, source);
            }
        }
        key @ SourceKey::Folder(_) => {
            if let Some(source) = catalog.source(&key) {
                super::folders::folder_detail(ui, catalog, source);
            }
        }
        _ => no_model_files(ui, cx, catalog),
    }
}

/// A name the design's parts give that no model file defines: who gives
/// it, and the way on, which is the model file that defines it.
fn undefined_detail(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, part: &PartRow) {
    let mut add = false;
    head(ui, &part.name, true, "No model file defines it", |ui| {
        add = Button::new("Add model file\u{2026}")
            .accent()
            .show(ui)
            .clicked();
    });
    let defined = [Fact::new("Defined in", "No model file of the project")];
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        super::users::facts(ui, cx, part, &[], &defined);
    });
    let pad = panel_inset(ui);
    ui.add_space(pad);
    ui.horizontal(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - pad).max(0.0));
            let (they, parts) = match part.used_by.as_slice() {
                [user] => (format!("{} names", user.spoken()), "the part"),
                users => (format!("{} parts name", users.len()), "the parts"),
            };
            let way_on = match super::users::replaceable(cx.model, &part.used_by) {
                Some(Ok(())) => format!(
                    "The Add model file\u{2026} button brings in the file that defines it, and \
                     the {} button gives {parts} another model.",
                    super::users::REPLACE_WITH
                ),
                Some(Err(refusal)) => format!(
                    "The Add model file\u{2026} button brings in the file that defines it. \
                     {refusal}"
                ),
                None => format!(
                    "Add the model file that defines it, or give {parts} another model from the \
                     Design workspace."
                ),
            };
            ui.label(
                egui::RichText::new(format!(
                    "{they} {}, and no model file of the project defines it, so a run cannot \
                     find it. {way_on}",
                    part.name
                ))
                .color(Tokens::get(ui.ctx()).color.text_dim),
            );
        });
    });
    if add {
        crate::workbench::models::ModelsFeature::add_model_files(cx);
    }
}

/// The head of the pane: a name, what it is, and its commands, on a band
/// ruled off from the facts under it.
pub(super) fn head(
    ui: &mut Ui,
    name: &str,
    mono: bool,
    line: &str,
    commands: impl FnOnce(&mut Ui),
) {
    rated_head(ui, name, mono, line, &[], "", commands);
}

/// [`head`] for a part: what it is, then its `ratings` that fit whole, given
/// up from the last, so a rating reads whole or not at all; then `rest`, cut
/// at its end, or left out where no more of it than an ellipsis would fit.
fn rated_head(
    ui: &mut Ui,
    name: &str,
    mono: bool,
    what: &str,
    ratings: &[String],
    rest: &str,
    commands: impl FnOnce(&mut Ui),
) {
    let t = Tokens::get(ui.ctx());
    let pad = panel_inset(ui);
    // As tall as the bar over the parts, on the ground that bar stands on,
    // and its commands at the compact height that bar gives its controls.
    let height = super::top_bar_height(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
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
    let name_font = if mono {
        theme::mono(tokens::FS_3, FontWeight::SemiBold)
    } else {
        theme::sans(tokens::FS_3, FontWeight::SemiBold)
    };
    let line_font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let job_of = |line: &str| {
        let mut job = LayoutJob::default();
        let mut put = |text: &str, font: &egui::FontId, color| {
            job.append(
                text,
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color,
                    valign: Align::Center,
                    ..Default::default()
                },
            );
        };
        put(name, &name_font, t.color.text);
        if !line.is_empty() {
            put("  \u{b7}  ", &line_font, t.color.text_faint);
            put(line, &line_font, t.color.text_dim);
        }
        job
    };
    let width_of = |line: &str| ui.painter().layout_job(job_of(line)).size().x;
    let mut line = what.to_owned();
    for rating in ratings {
        let longer = format!("{line} \u{b7} {rating}");
        if width_of(&longer) > words.width() {
            break;
        }
        line = longer;
    }
    if !rest.is_empty() {
        let lead = format!("{line} \u{b7} ");
        let room = words.width() - width_of(&lead);
        let cut = crate::ui::panels::elide_text(ui, rest, &line_font, room);
        if cut.chars().any(|c| c != '\u{2026}') {
            line = lead + &cut;
        }
    }
    let whole = std::iter::once(what)
        .chain(ratings.iter().map(String::as_str))
        .chain((!rest.is_empty()).then_some(rest))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let job = job_of(&line);
    let mut text = ui.new_child(
        UiBuilder::new()
            .max_rect(words)
            .layout(Layout::left_to_right(Align::Center)),
    );
    text.set_clip_rect(words.intersect(ui.clip_rect()));
    let shown = text.add(egui::Label::new(job).truncate());
    // What the row left out reads in full on hover.
    if line != whole {
        shown.on_hover_text(whole);
    }
}

/// `path` as a reader writes it: a file inside the project's folder from
/// that folder, `models\xdiscretes.lib`, any other in full, each without the
/// `\\?\` a canonical Windows path carries.
pub(super) fn shown_path(path: &std::path::Path, project: Option<&std::path::Path>) -> String {
    let plain = |path: &std::path::Path| {
        std::path::PathBuf::from(crate::diagnostics::display_source_path(path))
    };
    let full = plain(path);
    if let Some(folder) = project.map(plain)
        && let Ok(inside) = full.strip_prefix(&folder)
        && !inside.as_os_str().is_empty()
    {
        return inside.display().to_string();
    }
    full.display().to_string()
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
    let project_owned = catalog
        .source(&part.source)
        .is_some_and(|source| source.kept == Kept::Project);
    // Edit changes the part where it is kept, when RSpice may write it
    // there; a part of a model file can also be copied into the project.
    let writable = super::editor::writable(catalog, part);
    // The part's own edit, waiting with changes not saved: Edit picks it
    // up where it was left.
    let editing = cx.state.workspace.editing.as_ref();
    let waiting = editing.is_some_and(|edit| edit.key == part.key && edit.unsaved());
    let mut place = false;
    let mut edit = false;
    let mut edit_copy = false;
    let mut update = false;
    let mut copy = false;
    let mut locate = false;
    // A part whose file is not where the project expects it says so, in the
    // words every place gives the file, and offers Locate… as the file's
    // own pane does: a run cannot read the part until the file is found.
    let missing = match &part.source {
        SourceKey::File(name) => cx
            .model
            .model_file_status(name)
            .filter(|status| matches!(status.state, ModelFileState::NotFound { .. })),
        _ => None,
    };
    let locate_refusal = match &part.source {
        SourceKey::File(name) if missing.is_some() => cx.model.model_file_locate_refusal(name),
        _ => None,
    };
    let placement = super::in_hand::placement(part, cx.model);
    // What it is and its key ratings, then where it is written.
    let rest = match part.bins {
        1 => written_at(part),
        bins => format!("{bins} size bins \u{b7} {}", written_at(part)),
    };
    let ratings = part.key_ratings();
    let mono = part.functional.is_none();
    rated_head(ui, &part.name, mono, &part.kind, &ratings, &rest, |ui| {
        if part.in_folder.is_some() {
            copy = Button::new("Copy into project")
                .unavailable(cx.model.folder_file_copy_refusal())
                .show(ui)
                .clicked();
        } else {
            // Laid out from the right: Edit at the end, where a model the
            // project owns has it, and the copy beside it.
            if writable || waiting {
                edit = Button::new("Edit")
                    .unavailable(part.text_refusal().filter(|_| !waiting).map(str::to_owned))
                    .show(ui)
                    .clicked();
            }
            if !project_owned {
                edit_copy = Button::new("Edit a copy in this project")
                    .unavailable(part.text_refusal().map(str::to_owned))
                    .show(ui)
                    .clicked();
            }
        }
        let refusal = placement.as_ref().err().cloned();
        let mut button = Button::new("Place");
        // The accent marks the page's one action while it can be taken; a
        // refused Place is the kit's disabled button, whatever its accent.
        // Locate… takes it while the part's file is not found.
        if refusal.is_none() && missing.is_none() {
            button = button.accent();
        }
        place = button.unavailable(refusal).show(ui).clicked();
        if missing.is_some() {
            locate = Button::new("Locate\u{2026}")
                .accent()
                .unavailable(locate_refusal.clone())
                .show(ui)
                .on_hover_text("Point the project at the part's file where it is now.")
                .clicked();
        }
        if !part.older.is_empty() {
            update = Button::new("Update\u{2026}")
                .show(ui)
                .on_hover_text("See what the newer model changes before the design takes it.")
                .clicked();
        }
    });
    let mut facts = Vec::new();
    // A file copied into the project, or a model written in it, is kept in
    // it under no path a reader knows: it is named by its source's name.
    let kept_in_project = catalog
        .source(&part.source)
        .is_some_and(|source| matches!(source.kept, Kept::Copied | Kept::Project));
    let path = if kept_in_project {
        Some(part.source_name.clone())
    } else {
        part.path
            .as_deref()
            .map(|path| shown_path(path, catalog.project_folder.as_deref()))
    };
    if let Some(path) = path.as_deref() {
        let fact = Fact::path("File", path);
        facts.push(if missing.is_some() {
            fact.problem(Problem::Failure)
        } else {
            fact
        });
    }
    let section;
    if let Some(name) = part.section.as_deref() {
        section = name.to_owned();
        facts.push(Fact::new("Section", &section));
    }
    let where_written = std::mem::take(&mut facts);
    let said = missing
        .as_ref()
        .map(|status| format!("{}: {}", status.label(), status.detail()));
    if let Some(said) = said.as_deref() {
        facts.push(Fact::new("Status", said).problem(Problem::Failure));
    }
    let newer = newer_model_fact(part);
    if let Some(newer) = newer.as_deref() {
        facts.push(Fact::new("Newer model", newer));
    }
    if waiting {
        facts.push(Fact::new("Changes", "Not saved yet"));
    }
    let held = super::in_hand::copy_read(part, catalog);
    let not_yet = (part.in_folder.as_ref()).map(|file| {
        format!(
            "Not yet. Placing the part copies {} into the project, and a run reads it from there.",
            file.name
        )
    });
    if let Some(not_yet) = not_yet.as_deref() {
        facts.push(Fact::new("In the project", not_yet));
    }
    let on_a_part = part.form == PartForm::Card
        && (part.text.as_deref()).is_some_and(|text| crate::state::part_of_card(text).is_some());
    let instead = |held: &str| {
        if on_a_part {
            return format!("A run uses the copy in {held}.");
        }
        format!(
            "A run uses the copy in {held}. A part placed from here names this copy, and a run \
             then uses it for every {} that names no file.",
            part.name
        )
    };
    let also = if part.in_folder.is_some() {
        held.map(|held| format!("{held}, in this project. {}", instead(held)))
    } else if part.also_in.is_empty() {
        None
    } else if part.runs {
        Some(format!(
            "{}. A run uses this copy.",
            part.also_in.join(", ")
        ))
    } else {
        Some(format!(
            "{}. {}",
            part.also_in.join(", "),
            instead(held.unwrap_or(RSPICE_LIBRARY))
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
    let made_by = part.record.map(|record| {
        let sheet = &record.sheet;
        [
            ("Maker", record.made_by()),
            ("Order codes", record.order_codes.join(", ")),
            ("Also sold as", record.also_sold_as.join(", ")),
            (
                "Datasheet",
                format!("{}, {}, {}", sheet.number, sheet.revision, sheet.date),
            ),
        ]
    });
    for (label, said) in made_by
        .iter()
        .flatten()
        .filter(|(_, said)| !said.is_empty())
    {
        facts.push(Fact::new(label, said));
    }
    if !part.description.is_empty() && part.form == PartForm::Subcircuit {
        facts.push(Fact::new("Description", &part.description));
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        super::users::facts(ui, cx, part, &where_written, &facts);
    });
    let parameters = match &part.text {
        Some(text) => card::parameter_rows(
            &card::written_definition(text, part.form == PartForm::Subcircuit),
            part.form == PartForm::Subcircuit,
        ),
        None => Vec::new(),
    };
    let set = parameters
        .iter()
        .filter(|row| row.written.is_some())
        .count();
    // A part that takes no parameters has no Parameters view, and no bench
    // draws the curves of a device that runs on a functional part.
    let views: &[DetailTab] = if parameters.is_empty() {
        &[DetailTab::Curves, DetailTab::Text]
    } else if on_a_part {
        &[DetailTab::Parameters, DetailTab::Text]
    } else {
        &[DetailTab::Curves, DetailTab::Parameters, DetailTab::Text]
    };
    if !views.contains(&cx.state.workspace.tab) {
        cx.state.workspace.tab = views[0];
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
    // The curves stand on the pane's own ground, their benches a second row
    // of it under the tabs; the rows of a table and of a text on the body's.
    if cx.state.workspace.tab != DetailTab::Curves {
        let body = ui.available_rect_before_wrap();
        ui.painter().rect_filled(body, 0.0, t.color.bg_app);
    }
    match cx.state.workspace.tab {
        DetailTab::Curves if part.functional.is_some() && part.class != DeviceClass::OpAmp => {
            rspice_ui_kit::panels::empty_state(
                ui,
                rspice_ui_kit::panels::WorkbenchIcon::Results,
                "No curves for this part",
                "Of the functional parts, only the op-amp has a bench.",
            );
        }
        DetailTab::Curves if part.is_draft() => super::draft::show_curves(ui, cx),
        DetailTab::Curves => {
            let kind = if part.form == PartForm::Subcircuit {
                LibraryPartKind::Subcircuit
            } else {
                LibraryPartKind::Model
            };
            let of_the_build;
            let library = match part.file(&cx.model.model_library_manager) {
                Some(library) => library,
                None => {
                    of_the_build = functional_file(part).unwrap_or_else(|| {
                        crate::state::model_library::ModelLibrary::new("RSpice library")
                    });
                    &of_the_build
                }
            };
            super::super::model_curves::show_part_curves(
                ui,
                &super::super::model_curves::RunReads::of(cx.model),
                library,
                &part.card,
                kind,
                &part.datasheet,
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
            let comments = part.comments.lines().count();
            let first = part.line.map_or(0, |line| line.saturating_sub(comments));
            card_text(ui, &part.text_in_its_file(), first);
        }
    }
    if place {
        super::place_part_in_hand(cx);
    }
    if copy {
        let _ = super::copy_part_in_hand_into_project(cx);
    }
    let manager = &cx.model.model_library_manager;
    if edit {
        super::editor::open_part(&mut cx.state.workspace, catalog, manager, part, !writable);
    }
    if edit_copy {
        super::editor::copy_part(&mut cx.state.workspace, catalog, manager, part);
    }
    if update {
        cx.state.workspace.updating = Some(part.key.clone());
    }
    if locate && let SourceKey::File(name) = &part.source {
        crate::workbench::models::ModelsFeature::locate_model_file(cx, name);
    }
}

/// A functional part as a file of its own holding the text the library
/// writes for it: the bench measures it as it measures any subcircuit.
fn functional_file(part: &PartRow) -> Option<rspice_model_library::ModelLibrary> {
    use rspice_model_library::{ModelLibrary, ModelSourceContent, ModelSubcircuitInterface};
    part.functional?;
    let found = rspice_core::netlist::functional_library()
        .iter()
        .find(|found| found.name == part.card)?;
    let mut library = ModelLibrary::new("RSpice library");
    library.subcircuits.insert(
        found.name.clone(),
        ModelSubcircuitInterface {
            name: found.name.clone(),
            ports: found.ports.clone(),
            parameter_defaults: Default::default(),
            description: super::catalog::pin_sentence(&found.about).map(str::to_owned),
            file_path: None,
            source_line: None,
            section: None,
            calls: Vec::new(),
            power_mosfet: None,
        },
    );
    library.source_contents = vec![ModelSourceContent {
        path: "functional.lib".into(),
        bytes: found.text.as_bytes().to_vec().into(),
    }];
    Some(library)
}

/// What the part in hand says when the design keeps older text of it than
/// the RSpice library now writes: which placements, and from which version.
fn newer_model_fact(part: &PartRow) -> Option<String> {
    (!part.older.is_empty()).then(|| format!("Available. {}.", super::update::keeping(part)))
}

/// A part's parameters, grouped by what they govern. A value the card sets
/// stands bright and semibold by its bright name; a parameter left at the
/// engine's default has its name in the secondary text and a faint dash
/// for its value. Meanings and units stand a step back, defaults fainter.
/// A subcircuit's parameters are its names and the values it gives them.
/// The value open for entry comes with its default, which shows faint while
/// nothing is typed.
pub(super) fn parameter_table(
    ui: &mut Ui,
    rows: &[card::ParameterRow],
    state: &mut crate::ui::widgets::table::TableState,
    editor: Option<(crate::ui::widgets::table::CellEditor<'_>, Option<&str>)>,
    subcircuit: bool,
) -> crate::ui::widgets::table::TableResponse {
    let columns = parameter_columns(subcircuit);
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
    let (editor, hint) = editor.unzip();
    DataTable::new("workbench.models.parameters", &columns, rows.len())
        .state(state)
        .keys(&keys)
        .groups(&groups)
        .standard_rows()
        .editing(editor)
        .editing_hint(hint.flatten().unwrap_or_default())
        .max_height(ui.available_height())
        .show(ui, |index| {
            rows.get(index)
                .map_or_else(Vec::new, |row| parameter_cells(row, subcircuit))
        })
}

/// The least widths of a device's parameter columns: its name, value,
/// default, unit and meaning.
const DEVICE_WIDTHS: [f32; 5] = [84.0, 84.0, 76.0, 56.0, 160.0];
/// The least widths of a subcircuit's: its name and value.
const SUBCIRCUIT_WIDTHS: [f32; 2] = [120.0, 160.0];

/// The parameter table's columns, a device's or a subcircuit's.
fn parameter_columns(subcircuit: bool) -> Vec<Column> {
    if subcircuit {
        let [name, value] = SUBCIRCUIT_WIDTHS;
        return vec![
            Column::name("Parameter", name),
            Column::reading("Value", value),
        ];
    }
    let [name, value, default, unit, meaning] = DEVICE_WIDTHS;
    vec![
        Column::name("Parameter", name),
        Column::number("Value", value),
        Column::number("Default", default),
        Column::words("Unit", unit),
        Column::reading("Meaning", meaning),
    ]
}

/// A parameter's row in the table.
fn parameter_cells(row: &card::ParameterRow, subcircuit: bool) -> Vec<Cell> {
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
}

/// How wide [`parameter_table`] stands with every column whole: each as
/// wide as its head and its widest words, meanings and all, and the room
/// the table keeps clear of its scroll bar.
pub(super) fn parameter_table_width(ui: &Ui, rows: &[card::ParameterRow], subcircuit: bool) -> f32 {
    let cells = rows
        .iter()
        .map(|row| parameter_cells(row, subcircuit))
        .collect::<Vec<_>>();
    let least: &[f32] = if subcircuit {
        &SUBCIRCUIT_WIDTHS
    } else {
        &DEVICE_WIDTHS
    };
    let columns = parameter_columns(subcircuit);
    let widths = columns
        .iter()
        .zip(least)
        .enumerate()
        .map(|(at, (column, least))| {
            let column_cells = cells.iter().filter_map(|row| row.get(at));
            crate::ui::widgets::table::fitted_standard_width(ui, column.head(), column_cells)
                .max(*least)
        });
    widths.sum::<f32>() + crate::ui::widgets::table::scroll_room(ui)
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
        })
        .noted(ui.ctx());
}

/// A model file the navigator chose: how the project keeps it, what it
/// holds and where a run reads it.
fn file_detail(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog, source: &SourceRow) {
    let mut remove = false;
    let mut reread = false;
    let mut locate = false;
    let library = source.key == SourceKey::RSpiceLibrary;
    // The status every place that lists the file gives it.
    let status = match &source.key {
        SourceKey::File(name) => cx.model.model_file_status(name),
        _ => None,
    };
    let state = status.as_ref().map(|status| &status.state);
    let parameters = match &source.key {
        SourceKey::File(name) => super::parameters_of(&mut cx.state.workspace, cx.model)
            .get(name)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let line = file_line(source, catalog, parameters.len());
    head(ui, &source.name, false, &line, |ui| {
        if !library {
            remove = Button::new("Remove\u{2026}").show(ui).clicked();
            match state {
                Some(ModelFileState::NotFound { .. }) => {
                    locate = Button::new("Locate\u{2026}")
                        .accent()
                        .show(ui)
                        .on_hover_text("Point the project at the file where it is now.")
                        .clicked();
                }
                Some(ModelFileState::Changed { .. }) => {
                    reread = Button::new("Reload")
                        .accent()
                        .show(ui)
                        .on_hover_text("Read the file again as it is now.")
                        .clicked();
                }
                _ => {}
            }
        }
    });
    // A file copied into the project, or the models written in it, have no
    // path a reader knows: they are kept in the project, and the head says so.
    let path = source
        .path
        .as_deref()
        .filter(|_| !matches!(source.kept, Kept::Copied | Kept::Project))
        .map(|path| shown_path(path, catalog.project_folder.as_deref()));
    let mut facts = Vec::new();
    // A problem is stated in the words every place gives it; a sound file
    // states none.
    let problem = status.as_ref().and_then(|status| match status.mark() {
        ModelFileMark::None => None,
        ModelFileMark::Caution => Some(Problem::Warning),
        ModelFileMark::Error => Some(Problem::Failure),
    });
    if let Some(path) = path.as_deref() {
        let fact = Fact::path("Path", path);
        facts.push(match state {
            Some(ModelFileState::NotFound { .. }) => fact.problem(Problem::Failure),
            _ => fact,
        });
    }
    let said = status
        .as_ref()
        .map(|status| format!("{}: {}", status.label(), status.detail()));
    if let (Some(problem), Some(said)) = (problem, said.as_deref()) {
        facts.push(Fact::new("Status", said).problem(problem));
    }
    let shared = status.as_ref().and_then(|status| status.shared_words());
    if let Some(shared) = shared.as_deref() {
        facts.push(Fact::new("Defined twice", shared));
    }
    if !source.about.is_empty() {
        facts.push(Fact::new("About", &source.about));
    }
    // A file of parameters alone names them: they are all a run reads of it.
    let named = parameters.join(", ");
    if source.parts == 0 && !named.is_empty() {
        facts.push(Fact::new("Parameters", &named));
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
    if !source.skipped.is_empty() {
        skipped_rows(ui, source);
    }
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
    if locate && let SourceKey::File(name) = &source.key {
        crate::workbench::models::ModelsFeature::locate_model_file(cx, name);
    }
    if reread && let SourceKey::File(name) = &source.key {
        cx.state.reload = Some(name.clone());
    }
}

/// The definitions of a file that a run passes over, each by its name and
/// line with why, the whole of it: a file with many scrolls them in part of
/// the page, so that what follows stays in view.
fn skipped_rows(ui: &mut Ui, source: &SourceRow) {
    let meta = source.skipped.len().to_string();
    section_header(ui, "Skipped", Some(&meta));
    let labels = source
        .skipped
        .iter()
        .map(|skipped| {
            let elsewhere = skipped.file.as_ref().filter(|file| {
                let own = source.path.as_ref().and_then(|path| path.file_name());
                file.file_name() != own
            });
            let file = elsewhere.and_then(|file| file.file_name());
            let file = file.map(|file| format!(", {}", file.to_string_lossy()));
            let line = skipped.line.map(|line| format!(", line {line}"));
            format!(
                "{}{}{}",
                skipped.name,
                file.unwrap_or_default(),
                line.unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    let widest = fact_label_width(ui, labels.iter().map(String::as_str));
    let label_width = widest.min(ui.available_width() * 0.5);
    ScrollArea::vertical()
        .id_salt("workbench.models.file.skipped")
        .max_height(ui.available_height() * 0.5)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (label, skipped) in labels.iter().zip(&source.skipped) {
                fact_row_wrapped_on(ui, &Fact::new(label, &skipped.reason), label_width);
            }
        })
        .noted(ui.ctx());
}

/// `count` of `what`, `1 part` or `6 parameters`.
pub(super) fn counted(count: usize, what: &str) -> String {
    match count {
        1 => format!("1 {what}"),
        count => format!("{count} {what}s"),
    }
}

/// The line under a file's name: how the project keeps it, what it holds,
/// its parts and the parameters it sets, and its place in the lookup order.
fn file_line(source: &SourceRow, catalog: &Catalog, parameters: usize) -> String {
    let kept = match source.kept {
        Kept::Project => "Written in this project",
        Kept::Copied => "Copied into the project",
        Kept::Linked => "Linked where it is",
        Kept::Library => "Built into RSpice",
        Kept::Folder => "In a library folder",
    };
    let parts = match (source.parts, parameters) {
        (0, set) if set > 0 => counted(set, "parameter"),
        (parts, 0) => counted(parts, "part"),
        (parts, set) => format!(
            "{} \u{b7} {}",
            counted(parts, "part"),
            counted(set, "parameter")
        ),
    };
    let order = source.order.map(|order| {
        let last = catalog
            .sources
            .iter()
            .filter_map(|source| source.order)
            .max();
        if Some(order) == last {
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

/// A project with no model files of its own: what its parts are, and the
/// way to add a vendor's or a foundry's. A project with some shows them in
/// the navigator, and the page holds a part.
fn no_model_files(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    if catalog.has_files() {
        return;
    }
    let mut add = false;
    let pad = crate::workbench::layout::LayoutSpec::empty_pane_inset(ui.available_width()) as i8;
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(pad, 0))
        .show(ui, |ui| {
            empty_state_with_actions(
                ui,
                WorkbenchIcon::Models,
                "No model files yet",
                "The parts listed come with RSpice. Add a vendor's or a foundry's model \
                 files to use their parts; they are read before RSpice's own.",
                |ui| {
                    add = Button::new("Add model file\u{2026}")
                        .accent()
                        .show(ui)
                        .clicked();
                },
            );
        });
    if add {
        crate::workbench::models::ModelsFeature::add_model_files(cx);
    }
}
