//! The menu of the Configuration tables' rows, and the edits it makes. Each
//! item acts on every selected row at once as one edit of the configuration:
//! one change to the edits, which Apply commits as one step of Undo, and which
//! is refused whole, with the reason, when the configuration cannot hold it.
//! Bind to cell opens the picker that binds the rows to another cell.

use rspice_design::configuration_set::BindingTarget;

use super::bar::READ_ONLY;
use super::*;

use rspice_design::occurrence::DocumentOccurrence;

use crate::state::{
    CellViewRef, ConfigurationCellBinding, ConfigurationPlatform, ConfigurationSetDefinition,
    ConfigurationSetId, ConfigurationSetOverride, InstancePath, LibraryManager, ViewType,
};
use crate::workbench::app::dialogs::project::configuration_dialogs::open_bind_to_cell;
use crate::workbench::project::configuration_state::{
    BindingChange, ConfigurationRow, CopiedBinding, INHERITED, apply_binding_change,
    apply_cell_binding_change, cell_binding, instance_binding, placed_cells, placed_pins,
    set_cell_view, set_instance_view, target_fit, view_pins,
};
use rspice_ui_kit::widgets::MenuRowReason as _;

/// Where the open menu is remembered between frames.
const MENU_ID: &str = "workbench.project.configuration.row-menu";

/// What the menu offers, worked out once when it opens.
#[derive(Debug, Clone)]
struct RowMenu {
    at: egui::Pos2,
    /// The selected rows, the one the menu was asked on first.
    rows: Vec<MenuRow>,
    /// The view the first row is bound to.
    open: Option<BoundView>,
    /// Each view some selected row can be set to, and how many can.
    choices: Vec<(String, usize)>,
    /// Why nothing here can be changed, when it cannot.
    fixed: Option<&'static str>,
    /// The first row has a binding of its own.
    copyable: bool,
    /// Some selected row has a binding of its own.
    removable: bool,
    /// Every selected row is one instance below the top cell, or a cell:
    /// what a binding to another cell can stand in for.
    bindable: bool,
}

#[derive(Debug, Clone)]
struct MenuRow {
    row: ConfigurationRow,
    /// The views it can be set to.
    views: Vec<String>,
    /// Why what Copy binding put aside cannot go on it, when it cannot.
    paste_refusal: Option<String>,
}

/// The item the reader took.
enum Pick {
    Open,
    SetView(Option<String>),
    BindToCell,
    Remove,
    Copy,
    Paste,
}

/// Open the menu for `opening`'s rows when the table asked for it, draw it
/// while it is open, and do what the reader takes from it.
pub(super) fn row_menu(
    ui: &Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    id: Option<ConfigurationSetId>,
    resolution: &ConfigurationResolution,
    editable: bool,
    opening: Option<(Vec<ConfigurationRow>, egui::Pos2)>,
) {
    let ctx = ui.ctx();
    let menu_id = egui::Id::new(MENU_ID);
    let opened = opening.is_some();
    if let Some((rows, at)) = opening {
        let menu = facts(cx, id, resolution, editable, rows, at);
        ctx.data_mut(|data| data.insert_temp(menu_id, menu));
    } else if !egui::Popup::is_id_open(ctx, menu_id) {
        return;
    }
    let Some(menu) = ctx.data(|data| data.get_temp::<RowMenu>(menu_id)) else {
        return;
    };
    let Some(pick) = show(ui, menu_id, &menu, opened) else {
        return;
    };
    egui::Popup::close_id(ctx, menu_id);
    let rows = menu
        .rows
        .iter()
        .map(|row| row.row.clone())
        .collect::<Vec<_>>();
    match pick {
        Pick::Open => {
            if let Some(view) = menu.open {
                cx.wb.outbox.push(ProjectRequest::from(view));
            }
        }
        Pick::SetView(view) => {
            if let Some(id) = id {
                edit(cx, id, |definition| {
                    for row in &menu.rows {
                        let holds = view.as_deref().is_none_or(|view| {
                            row.views.iter().any(|held| held.eq_ignore_ascii_case(view))
                        });
                        if holds {
                            set_view(definition, &row.row, view.as_deref());
                        }
                    }
                });
            }
        }
        Pick::BindToCell => {
            if let Some(id) = id {
                open_bind_to_cell(
                    &mut cx.state.configuration_dialog,
                    cx.model,
                    &cx.state.configuration,
                    id,
                    rows,
                );
            }
        }
        Pick::Remove => {
            if let Some(id) = id {
                remove_bindings(cx, id, &rows);
            }
        }
        Pick::Copy => {
            let catalog = &cx.model.workspace.content.configuration_sets;
            let copied = id
                .and_then(|id| cx.state.configuration.definition(catalog, id))
                .zip(rows.first())
                .and_then(|(definition, row)| copy(definition, row));
            if copied.is_some() {
                cx.state.configuration.copied_binding = copied;
            }
        }
        Pick::Paste => {
            if let (Some(id), Some(copied)) = (id, cx.state.configuration.copied_binding.clone()) {
                edit(cx, id, |definition| {
                    for row in menu.rows.iter().filter(|row| row.paste_refusal.is_none()) {
                        paste(definition, resolution, &row.row, &copied);
                    }
                });
            }
        }
    }
}

/// Open the view `row` is bound to, if it is bound to one.
pub(super) fn open_view(
    cx: &mut Cx<'_, ProjectFeature>,
    resolution: &ConfigurationResolution,
    row: &ConfigurationRow,
) {
    if let Some(view) = view_to_open(&cx.model.library_manager, resolution, row) {
        cx.wb.outbox.push(ProjectRequest::from(view));
    }
}

/// Remove every binding `rows` hold of their own, as one edit: each
/// instance and cell goes back to what it inherits and runs its placed cell
/// again, and each pattern binding goes.
pub(super) fn remove_bindings(
    cx: &mut Cx<'_, ProjectFeature>,
    id: ConfigurationSetId,
    rows: &[ConfigurationRow],
) {
    edit(cx, id, |definition| {
        for row in rows {
            match row {
                ConfigurationRow::Instance(path) | ConfigurationRow::Pattern(path) => {
                    apply_binding_change(definition, path, &[], BindingChange::Remove);
                }
                ConfigurationRow::Cell { library, cell } => {
                    apply_cell_binding_change(
                        definition,
                        library,
                        cell,
                        &[],
                        BindingChange::Remove,
                    );
                }
            }
        }
    });
}

/// Make `change` to the shown configuration's edits: taken whole, or
/// refused with the reason the page states.
fn edit(
    cx: &mut Cx<'_, ProjectFeature>,
    id: ConfigurationSetId,
    change: impl FnOnce(&mut ConfigurationSetDefinition),
) {
    cx.state
        .configuration
        .edit(&cx.model.workspace.content.configuration_sets, id, change);
}

fn facts(
    cx: &Cx<'_, ProjectFeature>,
    id: Option<ConfigurationSetId>,
    resolution: &ConfigurationResolution,
    editable: bool,
    rows: Vec<ConfigurationRow>,
    at: egui::Pos2,
) -> RowMenu {
    let catalog = &cx.model.workspace.content.configuration_sets;
    let definition = id.and_then(|id| cx.state.configuration.definition(catalog, id));
    let own = |row: &ConfigurationRow| definition.is_some_and(|definition| owns(definition, row));
    let copied = cx.state.configuration.copied_binding.as_ref();
    let rows = rows
        .into_iter()
        .map(|row| MenuRow {
            views: views_for(resolution, &row),
            paste_refusal: match copied {
                Some(copied) => paste_refusal(cx, resolution, copied, &row),
                None => Some("No binding has been copied yet.".to_owned()),
            },
            row,
        })
        .collect::<Vec<_>>();
    let mut choices: Vec<(String, usize)> = Vec::new();
    for view in rows.iter().flat_map(|row| &row.views) {
        match choices
            .iter_mut()
            .find(|(choice, _)| choice.eq_ignore_ascii_case(view))
        {
            Some((_, count)) => *count += 1,
            None => choices.push((view.clone(), 1)),
        }
    }
    RowMenu {
        at,
        open: rows
            .first()
            .and_then(|row| view_to_open(&cx.model.library_manager, resolution, &row.row)),
        choices,
        fixed: match id {
            None => Some("Default cannot be changed. Create a configuration first."),
            Some(_) => (!editable).then_some(READ_ONLY),
        },
        copyable: rows.first().is_some_and(|row| own(&row.row)),
        removable: rows.iter().any(|row| own(&row.row)),
        bindable: !rows.is_empty() && rows.iter().all(|row| bindable(&row.row)),
        rows,
    }
}

/// Draw the menu over the page it opens from, so a greyed row says why
/// under the pointer; the item taken, if one was.
fn show(ui: &Ui, menu_id: egui::Id, menu: &RowMenu, opened: bool) -> Option<Pick> {
    let mut pick = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(menu.at),
        ui.layer_id(),
    )
    // A menu, not a stack of buttons: one column of full-width rows in the
    // menu style, as every desktop tool's context menu reads.
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .open_memory(opened.then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        let unless = |allowed: bool, reason| (!allowed).then_some(reason);
        if item(
            ui,
            "Open view",
            unless(menu.open.is_some(), "This row is bound to no view."),
        ) {
            pick = Some(Pick::Open);
        }
        let set_view = ui.add_enabled_ui(menu.fixed.is_none(), |ui| {
            rspice_ui_kit::widgets::menu_button(ui, "Set view to", |ui| {
                if item(ui, INHERITED, None) {
                    pick = Some(Pick::SetView(None));
                }
                let rows = menu.rows.len();
                for (view, count) in &menu.choices {
                    let label = if *count == rows {
                        view.clone()
                    } else {
                        format!("{view} ({count} of {rows})")
                    };
                    if item(ui, &label, None) {
                        pick = Some(Pick::SetView(Some(view.clone())));
                    }
                }
            })
            .response
        });
        if let Some(reason) = menu.fixed {
            let _ = set_view.inner.menu_row_reason(reason);
        }
        if item(
            ui,
            "Bind to cell\u{2026}",
            menu.fixed.or_else(|| {
                unless(
                    menu.bindable,
                    "Only an instance below the top cell, or a cell, can run another cell.",
                )
            }),
        ) {
            pick = Some(Pick::BindToCell);
        }
        let own = "No selected row has a binding of its own.";
        if item(
            ui,
            "Remove binding",
            menu.fixed.or_else(|| unless(menu.removable, own)),
        ) {
            pick = Some(Pick::Remove);
        }
        ui.separator();
        if item(
            ui,
            "Copy binding",
            unless(menu.copyable, "This row has no binding of its own."),
        ) {
            pick = Some(Pick::Copy);
        }
        let taking = menu.rows.iter().filter(|row| row.paste_refusal.is_none());
        let (taking, rows) = (taking.count(), menu.rows.len());
        let label = if taking == 0 || taking == rows {
            "Paste binding".to_owned()
        } else {
            format!("Paste binding ({taking} of {rows})")
        };
        let refusal = menu
            .rows
            .first()
            .and_then(|row| row.paste_refusal.as_deref());
        let refusal = refusal.filter(|_| taking == 0);
        if item(ui, &label, menu.fixed.or(refusal)) {
            pick = Some(Pick::Paste);
        }
    });
    pick
}

/// One menu item, greyed while there is a `refusal`, which it gives;
/// whether the reader took it.
fn item(ui: &mut Ui, label: &str, refusal: Option<&str>) -> bool {
    let row = ui.add_enabled(refusal.is_none(), egui::Button::new(label));
    let taken = row.clicked();
    if let Some(refusal) = refusal {
        let _ = row.menu_row_reason(refusal);
    }
    if taken {
        ui.close();
    }
    taken
}

/// The views `row` can be set to: its cell's, or for a pattern every view
/// the project holds.
fn views_for(resolution: &ConfigurationResolution, row: &ConfigurationRow) -> Vec<String> {
    let tables = &resolution.tables;
    let options = match row {
        ConfigurationRow::Instance(path) => resolution
            .instance(path)
            .and_then(|instance| tables.binding_options.get(instance.binding)),
        ConfigurationRow::Cell { library, cell } => tables
            .cell_rows
            .iter()
            .find(|shown| {
                shown.library.eq_ignore_ascii_case(library) && shown.cell.eq_ignore_ascii_case(cell)
            })
            .map(|shown| &shown.options),
        ConfigurationRow::Pattern(_) => return resolution.view_names.clone(),
    };
    // The first choice is Inherited, which the menu offers on its own.
    options
        .and_then(|options| tables.view_options.get(*options))
        .map_or_else(Vec::new, |choices| {
            choices.iter().skip(1).cloned().collect()
        })
}

/// A view a row is bound to, and its type.
#[derive(Debug, Clone)]
enum BoundView {
    /// The first view the instances of a cell resolved to.
    Cell(CellViewRef, ViewType),
    /// The view an instance resolved to, where the instance stands.
    Instance(DocumentOccurrence, ViewType),
}

impl From<BoundView> for ProjectRequest {
    fn from(view: BoundView) -> Self {
        match view {
            BoundView::Cell(reference, view_type) => Self::OpenView(reference, view_type),
            BoundView::Instance(at, view_type) => Self::OpenInstance(at, view_type),
        }
    }
}

/// The view `row` is bound to. A pattern names many instances and no one
/// view.
fn view_to_open(
    libraries: &LibraryManager,
    resolution: &ConfigurationResolution,
    row: &ConfigurationRow,
) -> Option<BoundView> {
    let view_type = |reference: &CellViewRef| {
        let cell = (libraries.get_library(&reference.library)?).get_cell(&reference.cell)?;
        Some(cell.get_view(&reference.view)?.view_type)
    };
    let reference = match row {
        ConfigurationRow::Instance(path) => {
            let occurrence = occurrence_at(resolution, path)?;
            let view_type = view_type(occurrence.terminal_master())?;
            return Some(BoundView::Instance(occurrence, view_type));
        }
        ConfigurationRow::Cell { library, cell } => {
            let shown = resolution.cells.iter().find(|shown| {
                shown.library.eq_ignore_ascii_case(library) && shown.cell.eq_ignore_ascii_case(cell)
            })?;
            CellViewRef::new(&shown.library, &shown.cell, shown.views_found.first()?)
        }
        ConfigurationRow::Pattern(_) => return None,
    };
    let view_type = view_type(&reference)?;
    Some(BoundView::Cell(reference, view_type))
}

/// The instance at `path` with the view it and each one above it resolved
/// to, or `None` while one of them resolved to none.
fn occurrence_at(resolution: &ConfigurationResolution, path: &str) -> Option<DocumentOccurrence> {
    let bindings = &resolution.hierarchy.as_ref().ok()?.bindings;
    let master = |path: &InstancePath| {
        let instance = resolution.instance(&path.to_string())?;
        let binding = bindings.get(instance.binding)?;
        (binding.status.is_resolved()).then(|| binding.reference.clone())
    };
    let mut at = InstancePath::root();
    let mut occurrence = DocumentOccurrence::rooted(master(&at)?);
    for segment in InstancePath::parse(path).ok()?.segments() {
        at = at.child(segment).ok()?;
        occurrence.descend(segment.clone(), master(&at)?);
    }
    Some(occurrence)
}

/// Whether a binding to another cell can stand in for `row`: an instance
/// below the top cell, or a cell. The top cell is the design itself, and a
/// pattern names instances of many cells.
fn bindable(row: &ConfigurationRow) -> bool {
    match row {
        ConfigurationRow::Instance(path) => {
            InstancePath::parse(path).is_ok_and(|path| !path.segments().is_empty())
        }
        ConfigurationRow::Cell { .. } => true,
        ConfigurationRow::Pattern(_) => false,
    }
}

/// Whether `row` holds a binding of its own in `definition`.
fn owns(definition: &ConfigurationSetDefinition, row: &ConfigurationRow) -> bool {
    match row {
        ConfigurationRow::Instance(path) => instance_binding(definition, path).is_some(),
        ConfigurationRow::Pattern(pattern) => pattern_binding(definition, pattern).is_some(),
        ConfigurationRow::Cell { library, cell } => {
            cell_binding(definition, library, cell).is_some()
        }
    }
}

fn pattern_binding<'a>(
    definition: &'a ConfigurationSetDefinition,
    pattern: &str,
) -> Option<&'a ConfigurationSetOverride> {
    definition.overrides.iter().find(|binding| {
        binding
            .instance_path
            .trim()
            .eq_ignore_ascii_case(pattern.trim())
    })
}

/// Make `view` the first view `row` tries, keeping the rest of its list
/// behind it, or with `None` stop it naming views so it inherits them.
fn set_view(
    definition: &mut ConfigurationSetDefinition,
    row: &ConfigurationRow,
    view: Option<&str>,
) {
    match row {
        ConfigurationRow::Instance(path) => set_instance_view(definition, path, view),
        ConfigurationRow::Cell { library, cell } => set_cell_view(definition, library, cell, view),
        ConfigurationRow::Pattern(pattern) => match view {
            None => apply_binding_change(definition, pattern, &[], BindingChange::Inherit),
            Some(view) => {
                if let Some(binding) = definition.overrides.iter_mut().find(|binding| {
                    binding
                        .instance_path
                        .trim()
                        .eq_ignore_ascii_case(pattern.trim())
                }) {
                    binding
                        .executable_views
                        .retain(|listed| !listed.eq_ignore_ascii_case(view));
                    binding.executable_views.insert(0, view.to_owned());
                }
            }
        },
    }
}

/// The binding `row` holds of its own, put aside for Paste binding.
fn copy(definition: &ConfigurationSetDefinition, row: &ConfigurationRow) -> Option<CopiedBinding> {
    let from_override = |binding: &ConfigurationSetOverride| CopiedBinding {
        target: binding.target.clone(),
        views: binding.executable_views.clone(),
        stop: binding.stop_view.clone(),
        platforms: Some(binding.eligible_platforms.clone()),
    };
    match row {
        ConfigurationRow::Instance(path) => instance_binding(definition, path).map(from_override),
        ConfigurationRow::Pattern(pattern) => {
            pattern_binding(definition, pattern).map(from_override)
        }
        ConfigurationRow::Cell { library, cell } => {
            cell_binding(definition, library, cell).map(|binding| CopiedBinding {
                target: binding.target.clone(),
                views: binding.executable_views.clone(),
                stop: binding.stop_view.clone(),
                platforms: None,
            })
        }
    }
}

/// Why `copied` cannot go on `row`, if it cannot: a cell's binding holds
/// nothing but a cell and views, a pattern's names no one cell, and a cell to
/// run has to hold the pins the row places.
fn paste_refusal(
    cx: &Cx<'_, ProjectFeature>,
    resolution: &ConfigurationResolution,
    copied: &CopiedBinding,
    row: &ConfigurationRow,
) -> Option<String> {
    let Some(target) = &copied.target else {
        let nothing = matches!(row, ConfigurationRow::Cell { .. }) && copied.views.is_empty();
        return nothing.then(|| "The copied binding names no view for a cell.".to_owned());
    };
    if !bindable(row) {
        return Some(format!(
            "The copied binding runs {}/{}. Only an instance below the top cell, or a cell, can run another cell.",
            target.library, target.cell
        ));
    }
    let rows = std::slice::from_ref(row);
    if places(resolution, row, target) {
        return None;
    }
    let view = copied.views.first().map_or("", String::as_str);
    let reference = CellViewRef::new(&target.library, &target.cell, view);
    let pins = view_pins(
        &cx.model.workspace,
        &cx.model.library_manager,
        &cx.model.schematic,
        &reference,
    );
    target_fit(&placed_pins(resolution, rows), pins.as_deref())
        .err()
        .map(|pins| {
            format!(
                "{} does not fit this row: {pins}.",
                reference.display_path()
            )
        })
}

/// Whether `row` places the cell `target` names: running it there takes no
/// binding to another cell.
fn places(
    resolution: &ConfigurationResolution,
    row: &ConfigurationRow,
    target: &BindingTarget,
) -> bool {
    placed_cells(resolution, std::slice::from_ref(row))
        .iter()
        .any(|(library, cell)| {
            library.eq_ignore_ascii_case(&target.library) && cell.eq_ignore_ascii_case(&target.cell)
        })
}

/// Give `row` the binding `copied` holds in place of its own: the cell to
/// run, the views, the stop, and on an instance or a pattern the platforms.
fn paste(
    definition: &mut ConfigurationSetDefinition,
    resolution: &ConfigurationResolution,
    row: &ConfigurationRow,
    copied: &CopiedBinding,
) {
    let target = copied
        .target
        .clone()
        .filter(|target| !places(resolution, row, target));
    let platforms = copied
        .platforms
        .clone()
        .unwrap_or_else(|| ConfigurationPlatform::ALL.to_vec());
    match row {
        ConfigurationRow::Instance(path) => {
            let Ok(path) = InstancePath::parse(path) else {
                return;
            };
            let key = path.fold_key();
            let existing = definition.overrides.iter().position(|existing| {
                InstancePath::parse(&existing.instance_path)
                    .is_ok_and(|exact| exact.fold_key() == key)
            });
            let binding = ConfigurationSetOverride {
                instance_path: path.to_string(),
                executable_views: copied.views.clone(),
                stop_view: copied.stop.clone(),
                eligible_platforms: platforms,
                target,
            };
            match existing {
                Some(index) => definition.overrides[index] = binding,
                None => definition.overrides.push(binding),
            }
        }
        ConfigurationRow::Pattern(pattern) => {
            if let Some(binding) = definition.overrides.iter_mut().find(|binding| {
                binding
                    .instance_path
                    .trim()
                    .eq_ignore_ascii_case(pattern.trim())
            }) {
                binding.executable_views = copied.views.clone();
                binding.stop_view = copied.stop.clone();
                binding.eligible_platforms = platforms;
            }
        }
        ConfigurationRow::Cell { library, cell } => {
            let existing = definition.cell_bindings.iter().position(|existing| {
                existing.library.eq_ignore_ascii_case(library)
                    && existing.cell.eq_ignore_ascii_case(cell)
            });
            let binding = ConfigurationCellBinding {
                library: library.clone(),
                cell: cell.clone(),
                executable_views: copied.views.clone(),
                stop_view: copied.stop.clone(),
                target,
            };
            match existing {
                Some(index) => definition.cell_bindings[index] = binding,
                None => definition.cell_bindings.push(binding),
            }
        }
    }
}
