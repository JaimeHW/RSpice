//! The parts page: the bar, the parts on the left and the part in hand on
//! the right, side by side, each as tall as the page. With nothing in hand
//! the page holds the first part the list shows.

use std::sync::Arc;

use egui::{Rect, Ui, UiBuilder, pos2, vec2};

use crate::ui::tokens::Tokens;
use crate::ui::widgets::{
    PAGE_BAR_GAP, PageBar, PageBarFilter, page_bar_kind, page_bar_width, select_width,
};
use crate::workbench::design_system::{WorkbenchIcon, empty_state_with_actions};
use crate::workbench::framework::feature::Cx;
use crate::workbench::layout::LayoutSpec;
use crate::workbench::models::ModelsFeature;

use rspice_app_workbench::workbench::app::parts_table::{PartsList, PartsTable};

use super::catalog::{Catalog, DeviceClass, FolderState, PartQuery, Rating, SourceKey};
use super::ratings::{self, RatingRanges};
use super::{ModelsWorkspace, detail};

/// The parts table, and the filter in the bar over it.
pub(crate) const TABLE_ID: &str = "workbench.models.parts";

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Arc<Catalog>) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let shown = shown(&mut cx.state.workspace, catalog);
    let stated = shown.stated.clone();
    let wanted = shown.wanted;
    let shown = shown.list;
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
        bar(ui, cx, catalog, shown.len(), &stated);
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
    let needs = wanted.unwrap_or_else(|| {
        let needs = needs(ui, &cx.state.workspace, catalog, &shown, &stated);
        if let Some(held) = cx.state.workspace.shown.as_mut() {
            held.wanted = Some(needs);
        }
        needs
    });
    let split = (page.right() - LayoutSpec::part_in_hand_width(page.width(), needs)).round();
    let across = split - page.left() < LayoutSpec::PARTS_NARROW;
    if across {
        bar(ui, cx, catalog, shown.len(), &stated);
        page = ui.available_rect_before_wrap();
    }
    let column = Rect::from_min_max(page.min, pos2(split, page.bottom()));
    let right = Rect::from_min_max(pos2(split + 1.0, page.top()), page.max);
    let mut left = column;
    if !across {
        let mut bar_ui = ui.new_child(UiBuilder::new().max_rect(column).id_salt("parts-bar"));
        bar_ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        bar(&mut bar_ui, cx, catalog, shown.len(), &stated);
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

/// How wide the parts stand with nothing in them cut: their bar with every
/// control at its own width, or their table with every column as wide as
/// its values and the band over each source's parts whole, whichever is
/// wider. Measured over every part the scope and the type list, those the
/// filter or a range hides too, so the divider holds still while the
/// reader narrows the list: again only when the parts, their type or the
/// scope change.
fn needs(
    ui: &Ui,
    workspace: &ModelsWorkspace,
    catalog: &Arc<Catalog>,
    shown: &Arc<PartsList>,
    stated: &[Rating],
) -> f32 {
    let unranged = RatingRanges::default();
    let whole = if workspace.filter.is_empty() && workspace.ratings == unranged {
        Arc::clone(shown)
    } else {
        Arc::new(PartsList::new(
            catalog,
            &workspace.scope,
            &PartQuery::new(""),
            workspace.class,
            unranged.kept(),
        ))
    };
    let kinds = select_width(ui, &kinds());
    let ratings = ratings::ratings_filter_width(ui, stated);
    let controls = if ratings > 0.0 {
        kinds + PAGE_BAR_GAP + ratings
    } else {
        kinds
    };
    let title = title(&workspace.scope, catalog);
    let bar = page_bar_width(
        ui,
        Some(&title),
        Some(&counted(whole.len())),
        true,
        controls,
    );
    bar.max(whole.width_wanted(ui))
}

/// What the bar calls the parts the scope lists.
fn title(scope: &SourceKey, catalog: &Catalog) -> String {
    match scope {
        SourceKey::All => "All parts".to_owned(),
        SourceKey::UsedInDesign => "Used in this design".to_owned(),
        key => catalog
            .source(key)
            .map_or_else(String::new, |source| source.name.clone()),
    }
}

/// How many parts the bar says the list holds.
fn counted(count: usize) -> String {
    match count {
        1 => "1 part".to_owned(),
        count => format!("{count} parts"),
    }
}

/// The choices of the bar's type select.
fn kinds() -> Vec<String> {
    DeviceClass::FILTER
        .iter()
        .map(|class| DeviceClass::plural(*class).to_owned())
        .collect()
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
        && (matches!(workspace.scope, SourceKey::All | SourceKey::UsedInDesign)
            || catalog.draft_in(&workspace.scope).is_some())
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

/// The parts last listed, the scope, type, filter and ranges that left
/// them, and the ratings the scope's parts of the type state.
#[derive(Debug, Clone)]
pub(super) struct Shown {
    scope: SourceKey,
    class: Option<DeviceClass>,
    filter: String,
    ranges: RatingRanges,
    list: Arc<PartsList>,
    stated: Arc<Vec<Rating>>,
    /// How wide every part the scope and the type list stands whole, once
    /// measured.
    wanted: Option<f32>,
}

/// The parts the scope, the type, the filter and the rating ranges leave,
/// worked out again only when one of them or the catalog changes.
fn shown(workspace: &mut ModelsWorkspace, catalog: &Arc<Catalog>) -> Shown {
    let last = workspace.shown.take();
    // The reader narrowed or widened the list where it stands: the filter,
    // the type or a range changed over the same parts.
    let reshaped = last.as_ref().is_some_and(|shown| {
        shown.scope == workspace.scope
            && (shown.class != workspace.class
                || shown.filter != workspace.filter
                || shown.ranges != workspace.ratings)
    });
    // A list of the same parts whose users alone changed is read again from
    // the index as it stands, not searched again.
    let held =
        last.filter(|shown| shown.scope == workspace.scope && shown.class == workspace.class);
    let held = held.and_then(|mut shown| {
        let used = shown.list.shows_used();
        let follows = shown.list.is_of(catalog)
            || Arc::get_mut(&mut shown.list).is_some_and(|list| list.follow(catalog, &shown.scope));
        if shown.list.shows_used() != used {
            shown.wanted = None;
        }
        follows.then_some(shown)
    });
    if let Some(shown) = &held
        && shown.filter == workspace.filter
        && shown.ranges == workspace.ratings
    {
        workspace.shown = held.clone();
        return shown.clone();
    }
    let class = workspace.class;
    let query = PartQuery::new(&workspace.filter);
    let list = Arc::new(PartsList::new(
        catalog,
        &workspace.scope,
        &query,
        class,
        workspace.ratings.kept(),
    ));
    // A part in hand the list no longer shows is let go for the first part
    // it does show, as the page holds one with nothing in hand.
    if reshaped
        && let Some(key) = workspace.selected.as_deref()
        && !list.holds(key)
    {
        workspace.selected = list.get(0).map(|part| part.key.clone());
    }
    // What the scope and the type state, and how wide their parts stand,
    // hold while the filter and the ranges change.
    let (stated, wanted) = match held {
        Some(held) => (held.stated, held.wanted),
        None => (
            Arc::new(ratings::stated(catalog, &workspace.scope, class)),
            None,
        ),
    };
    let shown = Shown {
        scope: workspace.scope.clone(),
        class,
        filter: workspace.filter.clone(),
        ranges: workspace.ratings.clone(),
        list,
        stated,
        wanted,
    };
    workspace.shown = Some(shown.clone());
    shown
}

/// The page's bar: where the parts come from and how many, the filter, the
/// type and the ranges of the ratings it states.
fn bar(
    ui: &mut Ui,
    cx: &mut Cx<'_, ModelsFeature>,
    catalog: &Catalog,
    count: usize,
    stated: &[Rating],
) {
    let workspace = &mut cx.state.workspace;
    let title = title(&workspace.scope, catalog);
    let count = counted(count);
    let mut query = workspace.filter.clone();
    let filter =
        PageBarFilter::new(TABLE_ID, "Filter parts").hint("Filter by name or rating\u{2026}");
    let mut class = workspace.class;
    let mut ranges = workspace.ratings.clone();
    PageBar::new()
        .height(super::top_bar_height(ui))
        .title(title)
        .count(count)
        .filter(filter, &mut query)
        .show(ui, |ui| {
            let choices = kinds();
            let at = DeviceClass::FILTER
                .iter()
                .position(|choice| *choice == class)
                .unwrap_or(0);
            if let Some(picked) =
                page_bar_kind(ui, "workbench.models.type", "Part type", &choices, at)
            {
                class = DeviceClass::FILTER[picked];
            }
            ratings::ratings_filter(ui, stated, &mut ranges);
        });
    let workspace = &mut cx.state.workspace;
    workspace.filter = query;
    workspace.ratings = ranges;
    // The ranges are of the type's ratings, which another type does not
    // state.
    if class != workspace.class {
        workspace.class = class;
        workspace.ratings = RatingRanges::default();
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
    if shown.is_empty() {
        let parameters = super::parameters_of(&mut cx.state.workspace, cx.model);
        no_parts(ui, &mut cx.state.workspace, catalog, &parameters);
        return;
    }
    // The head is a section band's grey, which lets its ground through: on
    // the panel's ground, as the navigator's band beside it stands, the two
    // read as one band across the split.
    let t = Tokens::get(ui.ctx());
    let head =
        rspice_ui_kit::panels::grid_row(ui).unwrap_or(rspice_ui_kit::widgets::table::TABLE_HEAD_H);
    let ground = ui.available_rect_before_wrap();
    ui.painter().rect_filled(
        Rect::from_min_size(ground.min, vec2(ground.width(), head)),
        0.0,
        t.color.bg_panel,
    );
    let workspace = &mut cx.state.workspace;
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
            super::editor::open_part(
                workspace,
                catalog,
                &cx.model.model_library_manager,
                part,
                false,
            );
        }
    }
    // A right-click selected its row, so the menu acts on the part in hand.
    let asked = response.context_menu.map(|asked| asked.position);
    super::menu::part_menu(ui, cx, asked);
}

/// The table's place when nothing is left to show: why, and the way back.
/// A model file that holds no parts but sets parameters, `parameters` by
/// its library, says so rather than that no part is of the type.
fn no_parts(
    ui: &mut Ui,
    workspace: &mut ModelsWorkspace,
    catalog: &Catalog,
    parameters: &super::FileParameters,
) {
    let typed = workspace.filter.trim().to_owned();
    let narrowed = !typed.is_empty() || workspace.class.is_some() || workspace.ratings.is_set();
    let set = match &workspace.scope {
        SourceKey::File(library) if !narrowed => parameters.get(library).map_or(0, Vec::len),
        _ => 0,
    };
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
    } else if workspace.ratings.is_set() {
        (
            "No part has ratings in that range".to_owned(),
            "Widen the range under Ratings, or clear it.".to_owned(),
        )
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
    } else if set > 0 {
        let name = catalog
            .source(&workspace.scope)
            .map_or_else(String::new, |source| source.name.clone());
        (
            format!("{name} holds no parts"),
            format!(
                "It sets {}, which a run reads; its pane names them.",
                super::detail::counted(set, "parameter")
            ),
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
        if folder.is_none() && narrowed {
            clear = crate::ui::widgets::Button::new("Clear the filter")
                .show(ui)
                .clicked();
        }
    });
    if clear {
        workspace.filter.clear();
        workspace.class = None;
        workspace.ratings = RatingRanges::default();
    }
}
