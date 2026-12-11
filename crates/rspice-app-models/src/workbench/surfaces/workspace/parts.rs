//! The parts page: the bar, the parts on the left and the part in hand on
//! the right, side by side, each as tall as the page. With nothing in hand
//! the page holds the first part the list shows.

use egui::{Rect, Ui, UiBuilder, pos2, vec2};

use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{Cell, Column, DataTable, Group, RowKey};
use crate::ui::widgets::{
    ActionPlace, PageBar, PageBarFilter, bar_actions, bar_button, page_bar_kind,
};
use crate::workbench::design_system::{WorkbenchIcon, empty_state_with_actions};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::catalog::{Catalog, DeviceClass, PartRow, SourceKey, rating_heads};
use super::{ModelsWorkspace, detail};

const TABLE_ID: &str = "workbench.models.parts";

/// The least the part in hand is given beside the parts.
const DETAIL_MIN: f32 = 400.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarAction {
    Add,
    New,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let shown = shown(&cx.state.workspace, catalog);
    hold_first(&mut cx.state.workspace, catalog, &shown);
    // The right of the page holds the part in hand, the file the navigator
    // chose, or, in a project with no model files, the way to add some.
    // With none of them, the list left nothing to hold, and says why across
    // the page.
    let workspace = &cx.state.workspace;
    let detail = workspace
        .selected
        .as_deref()
        .is_some_and(|key| catalog.part(key).is_some())
        || matches!(
            workspace.scope,
            SourceKey::File(_) | SourceKey::RSpiceLibrary
        )
        || !catalog.has_files();
    if !detail {
        bar(ui, cx, catalog, shown.len());
        let body = ui.available_rect_before_wrap();
        ui.painter().rect_filled(body, 0.0, t.color.bg_app);
        let mut table_ui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("parts-table"));
        table_ui.set_clip_rect(body.intersect(ui.clip_rect()));
        table(&mut table_ui, cx, catalog, &shown, body.width());
        ui.allocate_rect(body, egui::Sense::hover());
        return;
    }
    // The page splits from its top: the parts' bar stands over the parts
    // alone, and the head of the part or file in hand beside it, one bar's
    // height each, so the table's column heads face the first facts. The
    // parts take enough of the page that their bar keeps its commands out of
    // the More menu at a 1600-point window.
    let page = ui.available_rect_before_wrap();
    let detail_width = (page.width() * 0.43)
        .clamp(DETAIL_MIN, 820.0)
        .min(page.width() * 0.6);
    let split = (page.right() - detail_width).round();
    let column = Rect::from_min_max(page.min, pos2(split, page.bottom()));
    let right = Rect::from_min_max(pos2(split + 1.0, page.top()), page.max);
    let mut bar_ui = ui.new_child(UiBuilder::new().max_rect(column).id_salt("parts-bar"));
    bar_ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    bar(&mut bar_ui, cx, catalog, shown.len());
    let left = Rect::from_min_max(pos2(column.left(), bar_ui.min_rect().bottom()), column.max);
    // The parts stand on the body's ground, a step below the sources beside
    // them and the part in hand, which share the panel's.
    ui.painter().rect_filled(left, 0.0, t.color.bg_app);
    ui.painter().rect_filled(right, 0.0, t.color.bg_panel);
    ui.painter().vline(
        split + 0.5,
        page.y_range(),
        egui::Stroke::new(1.0, t.color.border),
    );
    let mut table_ui = ui.new_child(UiBuilder::new().max_rect(left).id_salt("parts-table"));
    table_ui.set_clip_rect(left.intersect(ui.clip_rect()));
    table(&mut table_ui, cx, catalog, &shown, left.width());
    let mut detail_ui = ui.new_child(UiBuilder::new().max_rect(right).id_salt("parts-detail"));
    detail_ui.set_clip_rect(right.intersect(ui.clip_rect()));
    detail::show(&mut detail_ui, cx, catalog);
    ui.allocate_rect(page, egui::Sense::hover());
}

/// With nothing in hand, hold the first part the list shows, so the right
/// of the page shows a part rather than the files the navigator lists. A
/// file the navigator chose shows its own facts there instead, and a project
/// with no model files of its own the way to add some.
fn hold_first(workspace: &mut ModelsWorkspace, catalog: &Catalog, shown: &[&PartRow]) {
    let held = workspace
        .selected
        .as_deref()
        .is_some_and(|key| catalog.part(key).is_some());
    if !held
        && matches!(workspace.scope, SourceKey::All | SourceKey::UsedInDesign)
        && catalog.has_files()
        && let Some(first) = shown.first()
    {
        workspace.selected = Some(first.key.clone());
    }
}

/// The parts the scope, the type and the filter leave, in lookup order.
fn shown<'a>(workspace: &ModelsWorkspace, catalog: &'a Catalog) -> Vec<&'a PartRow> {
    let words = workspace
        .filter
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    catalog
        .in_scope(workspace.scope.clone())
        .filter(|part| workspace.class.is_none_or(|class| part.class == class))
        .filter(|part| {
            let said = format!(
                "{} {} {} {}",
                part.name, part.kind, part.description, part.source_name
            )
            .to_lowercase();
            words.iter().all(|word| said.contains(word.as_str()))
        })
        .collect()
}

/// The page's bar: where the parts come from and how many, the filter, the
/// type, then Add model files and New model.
fn bar(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog, count: usize) {
    let workspace = &mut cx.state.workspace;
    let title = match &workspace.scope {
        SourceKey::All => "All parts".to_owned(),
        SourceKey::UsedInDesign => "Used in this design".to_owned(),
        key => catalog
            .source(key)
            .map_or_else(String::new, |source| source.name.clone()),
    };
    let count = match count {
        1 => "1 part".to_owned(),
        count => format!("{count} parts"),
    };
    let mut query = workspace.filter.clone();
    let filter =
        PageBarFilter::new(TABLE_ID, "Filter parts").hint("Filter by name or description\u{2026}");
    let mut class = workspace.class;
    let mut asked = None;
    PageBar::new()
        .compact()
        .title(title)
        .count(count)
        .filter(filter, &mut query)
        .show(ui, |ui| {
            let choices = DeviceClass::FILTER
                .iter()
                .map(|class| DeviceClass::plural(*class).to_owned())
                .collect::<Vec<_>>();
            let at = DeviceClass::FILTER
                .iter()
                .position(|choice| *choice == class)
                .unwrap_or(0);
            if let Some(picked) =
                page_bar_kind(ui, "workbench.models.type", "Part type", &choices, at)
            {
                class = DeviceClass::FILTER[picked];
            }
            bar_actions(
                ui,
                "workbench.models.bar",
                &[BarAction::Add, BarAction::New],
                |ui, action, place: ActionPlace| {
                    let label = match action {
                        BarAction::Add => "Add model files\u{2026}",
                        BarAction::New => "New model\u{2026}",
                    };
                    if bar_button(ui, place, label, None).clicked() {
                        asked = Some(action);
                    }
                },
            );
        });
    let workspace = &mut cx.state.workspace;
    workspace.filter = query;
    if class != workspace.class {
        workspace.class = class;
        workspace.table = Default::default();
    }
    match asked {
        Some(BarAction::Add) => crate::workbench::models::ModelsFeature::add_model_files(cx),
        Some(BarAction::New) => super::editor::ask_new(workspace),
        None => {}
    }
}

/// The parts table. Every part with its name, what it is and where it is
/// written; grouped by source in lookup order when it shows more than one.
fn table(
    ui: &mut Ui,
    cx: &mut Cx<'_, ModelsFeature>,
    catalog: &Catalog,
    shown: &[&PartRow],
    width: f32,
) {
    let workspace = &mut cx.state.workspace;
    if shown.is_empty() {
        no_parts(ui, workspace);
        return;
    }
    let several = shown.iter().any(|part| part.source != shown[0].source);
    // The part being edited marks its row while its changes are not saved.
    let held = workspace
        .editing
        .as_ref()
        .filter(|edit| edit.unsaved() && !edit.is_from_scratch())
        .map(|edit| edit.key.clone());
    let sections = shown.iter().any(|part| part.section.is_some());
    // A column with nothing in any row shown is not drawn: a foundry's
    // MOSFETs state no power ratings, and parts no design uses no count.
    let ratings = rating_heads(workspace.class)
        .iter()
        .copied()
        .filter(|head| {
            shown
                .iter()
                .any(|part| part.ratings.iter().any(|(rating, _)| rating == head))
        })
        .collect::<Vec<_>>();
    let used = shown.iter().any(|part| !part.used_by.is_empty());
    let narrow = width < 560.0;
    let mut columns = vec![
        Column::name("Name", 120.0),
        Column::reading("What it is", 160.0),
    ];
    if sections && !narrow {
        columns.push(Column::name("Section", 70.0));
    }
    for head in ratings.iter().filter(|_| !narrow) {
        columns.push(Column::number(*head, 64.0));
    }
    if used && !narrow {
        columns.push(Column::number("Used", 48.0).tooltip("How many of the design's parts use it"));
    }
    let keys = shown
        .iter()
        .map(|part| RowKey::Text(part.key.clone()))
        .collect::<Vec<_>>();
    let mut groups = Vec::new();
    if several {
        let mut last = None;
        for (index, part) in shown.iter().enumerate() {
            if last != Some(&part.source) {
                last = Some(&part.source);
                let order = catalog
                    .source(&part.source)
                    .and_then(|source| source.order)
                    .map_or_else(String::new, |order| format!("{order}. "));
                groups.push(Group::new(format!("{order}{}", part.source_name), index));
            }
        }
    }
    if let Some(selected) = workspace.selected.as_deref()
        && let Some(row) = shown.iter().position(|part| part.key == selected)
        && workspace.table.selected_row() != Some(row)
    {
        workspace
            .table
            .select(row, Some(RowKey::Text(selected.to_owned())));
    }
    let response = DataTable::new(TABLE_ID, &columns, shown.len())
        .state(&mut workspace.table)
        .keys(&keys)
        .groups(&groups)
        .standard_rows()
        .max_height(ui.available_height())
        .show(ui, |index| {
            let Some(part) = shown.get(index) else {
                return Vec::new();
            };
            let mut name = Cell::code(&part.name);
            if !part.runs {
                name = name.suffix("not used").dimmed();
            }
            if held.as_deref() == Some(part.key.as_str()) {
                name = name.unsaved();
            }
            let mut cells = vec![name, Cell::text(&part.kind).secondary()];
            if sections && !narrow {
                cells.push(
                    part.section
                        .as_deref()
                        .map_or_else(Cell::absent, |section| Cell::code(section).secondary()),
                );
            }
            for head in ratings.iter().filter(|_| !narrow) {
                cells.push(
                    part.ratings
                        .iter()
                        .find(|(rating, _)| rating == head)
                        .map_or_else(Cell::absent, |(_, value)| Cell::quantity(value)),
                );
            }
            if used && !narrow {
                cells.push(match part.used_by.len() {
                    0 => Cell::absent(),
                    used => Cell::number(used.to_string()),
                });
            }
            if !part.runs {
                cells = cells.into_iter().map(Cell::dimmed).collect();
            }
            cells
        });
    if response.selection_changed || response.clicked.is_some() {
        workspace.selected = workspace
            .table
            .selected_row()
            .and_then(|row| shown.get(row))
            .map(|part| part.key.clone());
        workspace.tab = super::DetailTab::Curves;
    }
    if let Some(row) = response.activate
        && let Some(part) = shown.get(row)
    {
        super::editor::open_part(workspace, catalog, part, false);
    }
}

/// The table's place when nothing is left to show: why, and the way back.
fn no_parts(ui: &mut Ui, workspace: &mut ModelsWorkspace) {
    let typed = workspace.filter.trim().to_owned();
    let (title, words) = if !typed.is_empty() {
        (
            format!("No part matches \u{201c}{typed}\u{201d}"),
            match workspace.class {
                Some(class) => format!(
                    "No part among the {} here has that name or description.",
                    DeviceClass::plural(Some(class)).to_lowercase()
                ),
                None => "No part here has that name or description.".to_owned(),
            },
        )
    } else if workspace.scope == SourceKey::UsedInDesign {
        (
            "The design uses no models yet".to_owned(),
            "Parts placed in the design that name a model are listed here.".to_owned(),
        )
    } else {
        (
            "No parts of this type".to_owned(),
            "Choose another type, or add the model files that hold them.".to_owned(),
        )
    };
    let mut clear = false;
    empty_state_with_actions(ui, WorkbenchIcon::Search, &title, &words, |ui| {
        if !typed.is_empty() || workspace.class.is_some() {
            clear = crate::ui::widgets::Button::new("Clear the filter")
                .show(ui)
                .clicked();
        }
    });
    if clear {
        workspace.filter.clear();
        workspace.class = None;
    }
}
