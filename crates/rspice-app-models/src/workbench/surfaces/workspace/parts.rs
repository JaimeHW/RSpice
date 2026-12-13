//! The parts page: the bar, the parts on the left and the part in hand on
//! the right, side by side, each as tall as the page. With nothing in hand
//! the page holds the first part the list shows.

use std::sync::Arc;

use egui::{Rect, Ui, UiBuilder, pos2, vec2};

use crate::ui::tokens::Tokens;
use crate::ui::widgets::{PageBar, PageBarFilter, page_bar_kind};
use crate::workbench::design_system::{WorkbenchIcon, empty_state_with_actions};
use crate::workbench::framework::feature::Cx;
use crate::workbench::layout::LayoutSpec;
use crate::workbench::models::ModelsFeature;

use rspice_app_workbench::workbench::app::parts_table::{PartsList, PartsTable};

use super::catalog::{Catalog, DeviceClass, FolderState, PartQuery, SourceKey};
use super::{ModelsWorkspace, detail};

/// The parts table, and the filter in the bar over it.
pub(crate) const TABLE_ID: &str = "workbench.models.parts";

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Arc<Catalog>) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let shown = shown(&mut cx.state.workspace, catalog);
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
            SourceKey::File(_) | SourceKey::RSpiceLibrary | SourceKey::Folder(_)
        )
        || !has_parts_of_its_own(catalog);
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
    // height each, so the table's column heads face the first facts. In a
    // small window the parts are too narrow for their bar, and it stands
    // across the page.
    let mut page = ui.available_rect_before_wrap();
    let split = (page.right() - LayoutSpec::part_in_hand_width(page.width())).round();
    let across = split - page.left() < LayoutSpec::PARTS_NARROW;
    if across {
        bar(ui, cx, catalog, shown.len());
        page = ui.available_rect_before_wrap();
    }
    let column = Rect::from_min_max(page.min, pos2(split, page.bottom()));
    let right = Rect::from_min_max(pos2(split + 1.0, page.top()), page.max);
    let mut left = column;
    if !across {
        let mut bar_ui = ui.new_child(UiBuilder::new().max_rect(column).id_salt("parts-bar"));
        bar_ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        bar(&mut bar_ui, cx, catalog, shown.len());
        left.min.y = bar_ui.min_rect().bottom();
    }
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
fn hold_first(workspace: &mut ModelsWorkspace, catalog: &Catalog, shown: &PartsList) {
    let held = workspace
        .selected
        .as_deref()
        .is_some_and(|key| catalog.part(key).is_some());
    if !held
        && matches!(workspace.scope, SourceKey::All | SourceKey::UsedInDesign)
        && has_parts_of_its_own(catalog)
        && let Some(first) = shown.get(0)
    {
        workspace.selected = Some(first.key.clone());
    }
}

/// Whether the page lists more than the parts RSpice comes with: a model file
/// of the project's, or a library folder.
fn has_parts_of_its_own(catalog: &Catalog) -> bool {
    catalog.has_files() || !catalog.folder_sources().is_empty()
}

/// The parts last listed, and the scope, type and filter that left them.
#[derive(Debug, Clone)]
pub(super) struct Shown {
    scope: SourceKey,
    class: Option<DeviceClass>,
    filter: String,
    list: Arc<PartsList>,
}

/// The parts the scope, the type and the filter leave, worked out again only when one of them or the catalog changes.
fn shown(workspace: &mut ModelsWorkspace, catalog: &Arc<Catalog>) -> Arc<PartsList> {
    if let Some(shown) = &workspace.shown
        && shown.list.is_of(catalog)
        && shown.scope == workspace.scope
        && shown.class == workspace.class
        && shown.filter == workspace.filter
    {
        return Arc::clone(&shown.list);
    }
    let class = workspace.class;
    let query = PartQuery::new(&workspace.filter);
    let list = Arc::new(PartsList::new(
        catalog,
        &workspace.scope,
        &query,
        class,
        |_| true,
    ));
    workspace.shown = Some(Shown {
        scope: workspace.scope.clone(),
        class,
        filter: workspace.filter.clone(),
        list: Arc::clone(&list),
    });
    list
}

/// The page's bar: where the parts come from and how many, the filter and
/// the type.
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
        PageBarFilter::new(TABLE_ID, "Filter parts").hint("Filter by name or rating\u{2026}");
    let mut class = workspace.class;
    PageBar::new()
        .height(super::top_bar_height(ui))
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
        });
    let workspace = &mut cx.state.workspace;
    workspace.filter = query;
    if class != workspace.class {
        workspace.class = class;
        workspace.table = Default::default();
    }
}

/// The parts table. Every part with its name, what it is and where it is
/// written; grouped by source in lookup order when it shows more than one.
fn table(
    ui: &mut Ui,
    cx: &mut Cx<'_, ModelsFeature>,
    catalog: &Catalog,
    shown: &PartsList,
    width: f32,
) {
    let workspace = &mut cx.state.workspace;
    if shown.is_empty() {
        no_parts(ui, workspace, catalog);
        return;
    }
    // The part being edited marks its row while its changes are not saved.
    let held = workspace
        .editing
        .as_ref()
        .filter(|edit| edit.unsaved() && !edit.is_from_scratch())
        .map(|edit| edit.key.clone());
    let response = PartsTable {
        id: TABLE_ID,
        shown,
        unsaved: held.as_deref(),
        selected: workspace.selected.as_deref(),
    }
    .show(ui, &mut workspace.table, width);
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
        && !part.is_undefined()
    {
        // A Verilog-A model has no card to open, and a library folder's part
        // none that is the project's: the text is beside it.
        if part.built_in_veriloga().is_some() || part.in_folder.is_some() {
            workspace.tab = super::DetailTab::Text;
        } else {
            super::editor::open_part(workspace, catalog, part, false);
        }
    }
    // A right-click selected its row, so the menu acts on the part in hand.
    let asked = response.context_menu.map(|asked| asked.position);
    super::menu::part_menu(ui, cx, asked);
}

/// The table's place when nothing is left to show: why, and the way back.
fn no_parts(ui: &mut Ui, workspace: &mut ModelsWorkspace, catalog: &Catalog) {
    let typed = workspace.filter.trim().to_owned();
    // A library folder with nothing filtered away says why it lists nothing.
    let folder = catalog
        .source(&workspace.scope)
        .filter(|source| source.parts == 0)
        .and_then(|source| super::folders::folder_of(catalog, source));
    let (title, words) = if let Some(folder) = folder {
        match &folder.state {
            FolderState::Reading => (
                "Reading the folder".to_owned(),
                "Its parts are listed here as its files are read.".to_owned(),
            ),
            FolderState::Unreadable(reason) => {
                ("This folder cannot be read".to_owned(), reason.clone())
            }
            FolderState::Read => (
                "No parts to list from this folder".to_owned(),
                "The table beside this says what each of its files holds.".to_owned(),
            ),
        }
    } else if !typed.is_empty() {
        (
            format!("No part matches \u{201c}{typed}\u{201d}"),
            match workspace.class {
                Some(class) => format!(
                    "No part among the {} here has that name, rating or description.",
                    DeviceClass::plural(Some(class)).to_lowercase()
                ),
                None => "No part here has that name, rating or description.".to_owned(),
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
        if folder.is_none() && (!typed.is_empty() || workspace.class.is_some()) {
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
