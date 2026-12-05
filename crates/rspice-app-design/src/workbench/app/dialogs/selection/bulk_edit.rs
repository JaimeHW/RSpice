//! Filtered selection and atomic schematic bulk editing.
//!
//! Queries reach the cell view in front, the blocks below it, one sheet or
//! the whole project, and an edit reaches every writable cell view its ticked
//! rows are in. A commit preflights every selected target, validates its
//! frozen document authority, and publishes all component changes as one
//! undo step: the cell view's own step when the edit stays in front, one
//! project step when it reaches other cell views.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use egui::{Align, Context, Layout, Margin, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_design::schematic::bom::BomField;
use rspice_design::schematic::tolerance::{DISTRIBUTION_KEY, TOLERANCE_KEY};
use rspice_design::schematic::tolerance::{ToleranceDistribution, supports_tolerance};
use rspice_ui_kit::icons::Icon;
use rspice_ui_kit::widgets::table::{self, Cell, Column, DataTable, Group, RowKey, TableState};

use super::bulk_filter::{
    SelectionBulkFilter, SelectionBulkFilterSession, SelectionBulkHierarchyScope,
};
use crate::state::bulk_edit::{SelectionBulkProperty, SelectionBulkUnsetBehavior};
use crate::state::bulk_edit::{
    apply_bulk_edit, mutate_component, parameter_key_from_filter, validate_bulk_value,
};
use crate::state::{
    Component, ComponentDisplayMode, ComponentType, SchematicSnapshot,
    parse_replacement_parameters_strict,
};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::{
    CheckState, Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize,
    DialogTransactionTone, FormRows,
};
pub(crate) use rspice_design::schematic::owned::bulk_edit::takes_instance_temperature;

use crate::workbench::app::SchematicEditAuthority;
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

pub const TITLE: &str = "Bulk edit";
pub const PRIMARY: &str = "Apply";

const BULK_PROPERTIES: [SelectionBulkProperty; 14] = [
    SelectionBulkProperty::Value,
    SelectionBulkProperty::ModelSection,
    SelectionBulkProperty::Temperature,
    SelectionBulkProperty::Tolerance,
    SelectionBulkProperty::ToleranceDistribution,
    SelectionBulkProperty::Display,
    SelectionBulkProperty::ParameterOverride,
    SelectionBulkProperty::Bom(BomField::Manufacturer),
    SelectionBulkProperty::Bom(BomField::Mpn),
    SelectionBulkProperty::Bom(BomField::Description),
    SelectionBulkProperty::Bom(BomField::Package),
    SelectionBulkProperty::Bom(BomField::VoltageRating),
    SelectionBulkProperty::Bom(BomField::CurrentRating),
    SelectionBulkProperty::Bom(BomField::PowerRating),
];

const fn bulk_property_label(value: SelectionBulkProperty) -> &'static str {
    match value {
        SelectionBulkProperty::Value => "Value",
        SelectionBulkProperty::ModelSection => "Model section",
        SelectionBulkProperty::Temperature => "Temperature",
        SelectionBulkProperty::Tolerance => "Tolerance",
        SelectionBulkProperty::ToleranceDistribution => "Tolerance distribution",
        SelectionBulkProperty::Display => "Display",
        SelectionBulkProperty::ParameterOverride => "Parameter override",
        SelectionBulkProperty::Bom(field) => field.label(),
    }
}

/// A part as the list knows it: the drawing it is in and its id there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SelectionBulkRowKey {
    view_key: String,
    object_id: u64,
}

#[derive(Debug, Clone)]
struct SelectionBulkRow {
    key: SelectionBulkRowKey,
    /// What kind of part the row is, by its palette name, as the Kind list
    /// names it.
    kind: String,
    object: String,
    /// Why no edit reaches the part whatever the property: its drawing is
    /// in a read-only library.
    lock: Option<String>,
}

impl SelectionBulkRow {
    fn editable(&self) -> bool {
        self.lock.is_none()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SelectionBulkEditAuthority {
    active: SchematicEditAuthority,
    active_key: String,
    design_management_revision: u64,
    project_buffers: Vec<(String, SchematicSnapshot)>,
}

impl SelectionBulkEditAuthority {
    fn capture(model: &Model) -> Self {
        let active_key = model.workspace.content.active_schematic_reference().key();
        let mut project_buffers = model
            .workspace
            .content
            .schematic_buffers
            .iter()
            .filter(|(key, _)| !key.eq_ignore_ascii_case(&active_key))
            .map(|(key, schematic)| {
                (
                    key.clone(),
                    SchematicSnapshot::capture(schematic.document()),
                )
            })
            .collect::<Vec<_>>();
        project_buffers.sort_by(|(left, _), (right, _)| left.cmp(right));
        Self {
            active: SchematicEditAuthority::capture(model),
            active_key,
            design_management_revision: model.workspace.content.design_management.revision(),
            project_buffers,
        }
    }

    fn stale_reason(&self, model: &Model) -> Option<String> {
        let reopen = |reason: &str| format!("{reason}. Close Bulk edit and open it again.");
        let current = crate::workbench::app::schematic_editor_request_source(model);
        if self.active.source.design_epoch != current.design_epoch {
            return Some(reopen("The design document changed"));
        }
        if self.active.source.document_epoch != current.document_epoch {
            return Some(reopen("The active schematic buffer changed"));
        }
        if self.active.source.topology_version != current.topology_version
            || !self
                .active
                .snapshot
                .is_equal_document(model.schematic.document())
        {
            return Some(reopen("The active schematic changed"));
        }
        if self.active.view_path != model.workspace.content.active_view.display_path()
            || self.active_key != model.workspace.content.active_schematic_reference().key()
        {
            return Some(reopen("The active cell/view changed"));
        }
        if !self.active.matches_source(&current) {
            return Some(reopen("The schematic source or editing scope changed"));
        }
        if self.active.grid_size != model.schematic.document().grid_size
            || self.active.document_policy != model.schematic.document().document_policy
        {
            return Some(reopen("The schematic grid or editing policy changed"));
        }
        if self.active.selection != model.schematic.session.editor.selection {
            return Some(reopen("The selected-object set changed"));
        }
        if self.design_management_revision != model.workspace.content.design_management.revision() {
            return Some(reopen("The sheet ownership catalog changed"));
        }
        let live_external = model
            .workspace
            .content
            .schematic_buffers
            .iter()
            .filter(|(key, _)| !key.eq_ignore_ascii_case(&self.active_key))
            .collect::<Vec<_>>();
        if live_external.len() != self.project_buffers.len() {
            return Some(reopen("The project schematic set changed"));
        }
        for (key, expected) in &self.project_buffers {
            let Some(live) = model.workspace.content.schematic_buffers.get(key) else {
                return Some(reopen("A project schematic was closed"));
            };
            if !expected.is_equal_document(live.document()) {
                return Some(reopen("A project schematic changed"));
            }
        }
        None
    }

    fn validate_commit(&self, model: &Model) -> Result<(), String> {
        self.active.validate(model, TITLE)?;
        if let Some(reason) = model.safe_mode.read_only_reason() {
            return Err(reason);
        }
        if let Some(reason) = self.stale_reason(model) {
            return Err(reason);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct SelectionBulkEditDialogState {
    pub open: bool,
    pub(crate) filter: SelectionBulkFilter,
    selected: BTreeSet<SelectionBulkRowKey>,
    pub(crate) property: SelectionBulkProperty,
    pub(crate) new_value: String,
    /// The sections a model section can be set to: those every ticked
    /// instance's library defines. Resolved when the filter, the property or
    /// a tick changes.
    pub bound_sections: Vec<String>,
    authority: Option<SelectionBulkEditAuthority>,
    pub(crate) error: Option<String>,
    table: TableState,
}

impl SelectionBulkEditDialogState {
    fn close(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionBulkBodyAction {
    None,
    /// The filter changed: what it now finds is ticked.
    FilterChanged,
    /// The property changed: the ticks stand, less the rows it cannot reach.
    PropertyChanged,
    /// A row was ticked or unticked.
    TicksChanged,
}

/// The rows Bulk edit opens with ticked: the parts selected on the canvas, and nothing when nothing is selected, as Virtuoso's Edit
/// Properties and KiCad's "selected only" scope start from the selection.
/// The filter lists what else could be ticked; it ticks nothing by itself
/// until it is changed. A selected row the property cannot reach stays
/// chosen, so the next property that can reach it finds it ticked.
fn selected_rows(model: &Model, rows: &[SelectionBulkRow]) -> BTreeSet<SelectionBulkRowKey> {
    let active_key = model.workspace.content.active_schematic_reference().key();
    let selection = &model.schematic.session.editor.selection;
    rows.iter()
        .filter(|row| {
            row.key.view_key.eq_ignore_ascii_case(&active_key)
                && selection.components.contains(&row.key.object_id)
        })
        .map(|row| row.key.clone())
        .collect()
}

pub fn open_selection_bulk_edit_dialog(
    dialog: &mut SelectionBulkEditDialogState,
    filters: &SelectionBulkFilterSession,
    model: &Model,
) {
    let filter = filters.active.clone();
    let authority = SelectionBulkEditAuthority::capture(model);
    let property = SelectionBulkProperty::default();
    let rows = build_rows(model, &filter);
    let selected = selected_rows(model, &rows);
    let bound_sections = bound_library_sections(model, &rows, &selected);
    // Nothing is proposed: the value is the user's to choose, and Apply
    // waits for it.
    *dialog = SelectionBulkEditDialogState {
        open: true,
        filter,
        selected,
        property,
        new_value: String::new(),
        bound_sections,
        authority: Some(authority),
        error: None,
        table: TableState::default(),
    };
}

pub fn render_selection_bulk_edit_dialog(
    bulk_edit: &mut SelectionBulkEditDialogState,
    filters: &mut SelectionBulkFilterSession,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !bulk_edit.open {
        return;
    }
    let (rows, kinds) = build_rows_and_kinds(model, &bulk_edit.filter);
    let plan = plan_rows(
        model,
        &rows,
        &bulk_edit.selected,
        bulk_edit.property,
        &bulk_edit.new_value,
        &bulk_edit.filter.current_property,
    );
    let stale = bulk_edit
        .authority
        .as_ref()
        .and_then(|authority| authority.stale_reason(model));
    let write_allowed = !model.schematic_edit_read_only() && !model.safe_mode.project_read_only();
    let primary_enabled =
        write_allowed && stale.is_none() && plan.error.is_none() && plan.changed() > 0;
    let (hint, tone) = plan_hint(bulk_edit, &rows, &plan);
    let error = bulk_edit
        .error
        .as_deref()
        .or(stale.as_deref())
        .map(str::to_owned);
    let mut dialog = Dialog::new(TITLE, PRIMARY)
        .description("Change one property on the ticked parts, as one undo step.")
        .size(DialogSize::Manager)
        .flush_body()
        .overlay_scrollbar()
        .ghost("Cancel")
        .primary_enabled(primary_enabled)
        .primary_on_enter(false)
        .initial_focus(DialogInitialFocus::BodyControl)
        .hint(hint)
        .hint_tone(tone);
    if !write_allowed {
        dialog = dialog.transaction_state(
            DialogTransactionTone::Progress,
            "Read only",
            "This schematic cannot be edited. The filter still works.",
        );
    } else if let Some(error) = error.as_deref() {
        dialog =
            dialog.transaction_state(DialogTransactionTone::Error, "Nothing was changed", error);
    }

    let mut action = SelectionBulkBodyAction::None;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        action = selection_bulk_body(ui, &mut *bulk_edit, &rows, &kinds, &plan);
        None
    });
    handle_selection_bulk_body_action(bulk_edit, filters, model, action);

    match choice {
        DialogChoice::Primary => {
            if let Err(error) = commit_selection_bulk_edit(bulk_edit, model, workbench) {
                bulk_edit.error = Some(error);
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            bulk_edit.close();
        }
        DialogChoice::None | DialogChoice::Secondary => {}
    }
}

fn handle_selection_bulk_body_action(
    bulk_edit: &mut SelectionBulkEditDialogState,
    filters: &mut SelectionBulkFilterSession,
    model: &Model,
    action: SelectionBulkBodyAction,
) {
    match action {
        SelectionBulkBodyAction::None => {}
        SelectionBulkBodyAction::FilterChanged => {
            filters.active = bulk_edit.filter.clone();
            tick_what_the_filter_finds(bulk_edit, model);
        }
        SelectionBulkBodyAction::PropertyChanged | SelectionBulkBodyAction::TicksChanged => {
            let rows = build_rows(model, &bulk_edit.filter);
            refresh_bound_sections(bulk_edit, model, &rows);
            if action == SelectionBulkBodyAction::PropertyChanged
                && bulk_edit.property == SelectionBulkProperty::Display
            {
                bulk_edit.new_value = first_ticked_display(model, &rows, &bulk_edit.selected)
                    .label()
                    .to_owned();
            }
            bulk_edit.error = None;
        }
    }
}

/// How the first ticked part is lettered: what the Display list opens on,
/// as a property list opens on the value it edits. With nothing ticked it
/// opens on Inherit, what an untouched part is lettered by.
fn first_ticked_display(
    model: &Model,
    rows: &[SelectionBulkRow],
    selected: &BTreeSet<SelectionBulkRowKey>,
) -> ComponentDisplayMode {
    let active = model.workspace.content.active_schematic_reference().key();
    rows.iter()
        .filter(|row| selected.contains(&row.key))
        .find_map(|row| row_part(model, &active, row).map(|component| component.display_mode))
        .unwrap_or(ComponentDisplayMode::Inherit)
}

/// After the filter changed: what it finds is ticked, and everything read
/// from the ticks is read again, the model sections they can take among it.
fn tick_what_the_filter_finds(bulk_edit: &mut SelectionBulkEditDialogState, model: &Model) {
    let rows = build_rows(model, &bulk_edit.filter);
    bulk_edit.selected = rows
        .iter()
        .filter(|row| row.editable())
        .map(|row| row.key.clone())
        .collect();
    refresh_bound_sections(bulk_edit, model, &rows);
    bulk_edit.error = None;
    bulk_edit.authority = Some(SelectionBulkEditAuthority::capture(model));
}

fn commit_selection_bulk_edit(
    bulk_edit: &mut SelectionBulkEditDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
) -> Result<(), String> {
    let dialog = &*bulk_edit;
    let authority = dialog
        .authority
        .as_ref()
        .ok_or_else(|| "Bulk-edit document authority is missing.".to_owned())?;
    authority.validate_commit(model)?;
    let rows = build_rows(model, &dialog.filter);
    let section = dialog.new_value.trim();
    if dialog.property == SelectionBulkProperty::ModelSection
        && !section.is_empty()
        && !section.eq_ignore_ascii_case("inherit")
        && !means_default(dialog.property, section)
        && !bound_library_sections(model, &rows, &dialog.selected)
            .iter()
            .any(|bound| bound.eq_ignore_ascii_case(section))
    {
        return Err(format!(
            "Section {section} is not defined by every ticked part's library."
        ));
    }
    let plan = plan_rows(
        model,
        &rows,
        &dialog.selected,
        dialog.property,
        &dialog.new_value,
        &dialog.filter.current_property,
    );
    if let Some(error) = plan.error {
        return Err(error);
    }
    let edits = plan.edits;
    let in_front_alone = edits
        .iter()
        .all(|(key, _)| key.eq_ignore_ascii_case(&authority.active_key));
    let changed = if in_front_alone {
        // The cell view's own step, with what changed left selected.
        let changing_ids = edits
            .values()
            .flatten()
            .map(|(expected, _)| expected.id)
            .collect::<BTreeSet<_>>();
        let (value, unset) = effective_change(dialog.property, &dialog.new_value);
        apply_bulk_edit(
            &mut model.schematic,
            &changing_ids,
            dialog.property,
            &value,
            unset,
            Some(&dialog.filter.current_property),
        )?
        .changed
    } else {
        let edits = edits
            .into_iter()
            .map(|(key, pairs)| {
                cell_view_of(&key)
                    .map(|reference| (reference, pairs))
                    .ok_or_else(|| format!("{key} is not a cell view."))
            })
            .collect::<Result<Vec<_>, String>>()?;
        model.replace_components_across_cell_views(&edits, "Bulk edit schematic properties")?
    };
    if changed == 0 {
        return Err("The selected objects already satisfy the requested value.".to_owned());
    }
    sync_active_schematic(model, workbench);
    let changed = format!(
        "Bulk edit changed {} object{}",
        changed,
        if changed == 1 { "" } else { "s" },
    );
    let analyses = model.sim_setup.enabled_analysis_instance_count();
    workbench.prompt(if changes_the_circuit(dialog.property) && analyses > 0 {
        format!(
            "{changed}; {analyses} enabled analys{} affected.",
            if analyses == 1 { "is" } else { "es" },
        )
    } else {
        format!("{changed}.")
    });
    bulk_edit.close();
    Ok(())
}

/// What one part's property reads: a value it holds, the default it
/// inherits, or nothing at all.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading {
    Held(String),
    Inherited,
    Empty,
}

/// What Apply does to one listed part.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowChange {
    /// The property does not reach the part: why, in a few words.
    Skipped(String),
    /// The part is not ticked, or Apply has no value yet: it keeps what it
    /// reads.
    Stays(Reading),
    /// The ticked part already reads the new value.
    Unchanged(Reading),
    /// The ticked part goes from the first reading to the second.
    Changes(Reading, Reading),
}

impl RowChange {
    fn from(&self) -> &Reading {
        match self {
            Self::Skipped(_) => &Reading::Empty,
            Self::Stays(from) | Self::Unchanged(from) | Self::Changes(from, _) => from,
        }
    }
}

/// What Apply would do, worked out from the rows, the ticks and the new
/// value: each row's change, in the rows' order, and the edits by cell view.
#[derive(Debug, Clone, Default)]
struct BulkPlan {
    rows: Vec<RowChange>,
    edits: BTreeMap<String, Vec<(Component, Component)>>,
    /// Why the new value is refused for every part alike.
    error: Option<String>,
}

impl BulkPlan {
    fn changed(&self) -> usize {
        self.edits.values().map(Vec::len).sum()
    }

    fn skipped(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row, RowChange::Skipped(_)))
            .count()
    }
}

/// Each row's change and the edits Apply writes. A part the property does
/// not reach is skipped with the reason; a ticked part whose edit is refused
/// is skipped with the refusal, and the others still change.
fn plan_rows(
    model: &Model,
    rows: &[SelectionBulkRow],
    selected: &BTreeSet<SelectionBulkRowKey>,
    property: SelectionBulkProperty,
    value: &str,
    current_property: &str,
) -> BulkPlan {
    let (value, unset) = effective_change(property, value);
    let normalized = validate_bulk_value(property, &value, unset, Some(current_property));
    let parameter_key = (property == SelectionBulkProperty::ParameterOverride)
        .then(|| parameter_key_from_filter(&value, None).ok())
        .flatten();
    let reading_key = (property == SelectionBulkProperty::ParameterOverride)
        .then(|| parameter_key_from_filter(&value, Some(current_property)).ok())
        .flatten();
    let active = model.workspace.content.active_schematic_reference().key();
    // Each drawing's parts by id once, rather than a search per row.
    let mut documents = BTreeMap::<&str, std::collections::HashMap<u64, &Component>>::new();
    for row in rows {
        documents
            .entry(row.key.view_key.as_str())
            .or_insert_with(|| {
                row_document(model, &active, &row.key.view_key)
                    .map(|document| {
                        document
                            .components
                            .iter()
                            .map(|component| (component.id, component))
                            .collect()
                    })
                    .unwrap_or_default()
            });
    }
    let mut plan = BulkPlan {
        error: normalized
            .as_ref()
            .err()
            .filter(|_| {
                !value.trim().is_empty() || unset != SelectionBulkUnsetBehavior::SetExplicitValue
            })
            .cloned(),
        ..BulkPlan::default()
    };
    for row in rows {
        let Some(component) = documents
            .get(row.key.view_key.as_str())
            .and_then(|parts| parts.get(&row.key.object_id))
        else {
            plan.rows
                .push(RowChange::Skipped("No longer in the drawing".to_owned()));
            continue;
        };
        if let Some(reason) = row
            .lock
            .clone()
            .or_else(|| property_out_of_reach(model, component, property).map(str::to_owned))
        {
            plan.rows.push(RowChange::Skipped(reason));
            continue;
        }
        let from = reading(component, property, reading_key.as_deref());
        let Ok(normalized) = normalized.as_deref() else {
            plan.rows.push(RowChange::Stays(from));
            continue;
        };
        if !selected.contains(&row.key) {
            plan.rows.push(RowChange::Stays(from));
            continue;
        }
        let mut candidate = (*component).clone();
        match mutate_component(
            &mut candidate,
            property,
            normalized,
            unset,
            parameter_key.as_deref(),
        ) {
            Ok(true) => {
                let to = reading(&candidate, property, reading_key.as_deref());
                plan.rows.push(RowChange::Changes(from, to));
                plan.edits
                    .entry(row.key.view_key.clone())
                    .or_default()
                    .push(((*component).clone(), candidate));
            }
            Ok(false) => plan.rows.push(RowChange::Unchanged(from)),
            Err(error) => plan.rows.push(RowChange::Skipped(error)),
        }
    }
    plan
}

/// Why `property` does not reach `component` though its drawing can be
/// edited, in a few words, or `None` when it does. A model section needs a
/// model library the project holds, which a block's schematic is not.
fn property_out_of_reach(
    model: &Model,
    component: &Component,
    property: SelectionBulkProperty,
) -> Option<&'static str> {
    match property {
        SelectionBulkProperty::ModelSection
            if !component.library_cell.as_ref().is_some_and(|binding| {
                model
                    .model_library_manager
                    .get_library(&binding.library)
                    .is_some()
            }) =>
        {
            Some("No model library")
        }
        SelectionBulkProperty::Temperature if !takes_instance_temperature(component.kind) => {
            Some("Takes no temperature")
        }
        SelectionBulkProperty::Tolerance | SelectionBulkProperty::ToleranceDistribution
            if !supports_tolerance(component.kind) =>
        {
            Some("Has no tolerance")
        }
        SelectionBulkProperty::Temperature
        | SelectionBulkProperty::Tolerance
        | SelectionBulkProperty::ToleranceDistribution
        | SelectionBulkProperty::ParameterOverride
            if parse_replacement_parameters_strict(&component.params).is_err() =>
        {
            Some("Invalid parameters")
        }
        _ => None,
    }
}

/// What `property` reads on `component`. A parameter is read under `key`,
/// the name the new value or the filter gives.
fn reading(component: &Component, property: SelectionBulkProperty, key: Option<&str>) -> Reading {
    let held = |text: &str| {
        if text.trim().is_empty() {
            Reading::Empty
        } else {
            Reading::Held(text.to_owned())
        }
    };
    let parameter = |key: &str| {
        parse_replacement_parameters_strict(&component.params)
            .ok()
            .and_then(|parameters| parameters.get(&key.to_ascii_lowercase()).cloned())
            .map_or(Reading::Inherited, Reading::Held)
    };
    match property {
        SelectionBulkProperty::Value => held(&component.value),
        SelectionBulkProperty::ModelSection => component
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_section.as_deref())
            .map_or(Reading::Inherited, held),
        SelectionBulkProperty::Temperature => parameter("temp"),
        SelectionBulkProperty::Tolerance => parameter(TOLERANCE_KEY),
        SelectionBulkProperty::ToleranceDistribution => parameter(DISTRIBUTION_KEY),
        SelectionBulkProperty::Display => match component.display_mode {
            ComponentDisplayMode::Inherit => Reading::Inherited,
            mode => Reading::Held(mode.label().to_owned()),
        },
        SelectionBulkProperty::ParameterOverride => key.map_or(Reading::Empty, parameter),
        SelectionBulkProperty::Bom(field) => held(component.bom.get(field)),
    }
}

/// The line beside the buttons: what Apply would do, or what it waits on.
fn plan_hint(
    dialog: &SelectionBulkEditDialogState,
    rows: &[SelectionBulkRow],
    plan: &BulkPlan,
) -> (String, DialogHintTone) {
    if let Some(reason) = missing_value_reason(dialog) {
        return (reason.to_owned(), DialogHintTone::Neutral);
    }
    if let Some(error) = &plan.error {
        return (error.clone(), DialogHintTone::Error);
    }
    let ticked = rows
        .iter()
        .zip(&plan.rows)
        .filter(|(row, change)| {
            !matches!(change, RowChange::Skipped(_)) && dialog.selected.contains(&row.key)
        })
        .count();
    let changed = plan.changed();
    let line = if ticked == 0 && changed == 0 {
        "Tick the parts to change.".to_owned()
    } else if changed == 0 {
        "The ticked parts already read this.".to_owned()
    } else {
        let mut line = match changed {
            1 => "1 part changes".to_owned(),
            count => format!("{count} parts change"),
        };
        match plan.skipped() {
            0 => {}
            1 => line.push_str("; 1 is skipped"),
            count => line.push_str(&format!("; {count} are skipped")),
        }
        line.push('.');
        line
    };
    (line, DialogHintTone::Neutral)
}

/// The parts the edit picks on the left, the property and its new value
/// under them, and on the right every part in reach with what it reads now
/// and what Apply leaves it reading: the layout Renumber parts reads in.
fn selection_bulk_body(
    ui: &mut Ui,
    dialog: &mut SelectionBulkEditDialogState,
    rows: &[SelectionBulkRow],
    kinds: &[String],
    plan: &BulkPlan,
) -> SelectionBulkBodyAction {
    let mut action = SelectionBulkBodyAction::None;
    // Nothing in this body may widen it: a long value is elided in its cell.
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    let top = ui.cursor().min;
    let width = ui.available_width();
    let mut left = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(top, vec2(CHOICES_WIDTH, BODY_HEIGHT)))
            .layout(Layout::top_down(Align::Min)),
    );
    choices_column(&mut left, dialog, kinds, &mut action);
    let rule_x = top.x + CHOICES_WIDTH;
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(
                pos2(rule_x + 1.0, top.y),
                vec2((width - CHOICES_WIDTH - 1.0).max(0.0), BODY_HEIGHT),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    parts_table(&mut right, dialog, rows, plan, &mut action);
    let height = left.min_rect().height().max(right.min_rect().height());
    ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let t = Tokens::get(ui.ctx());
    ui.painter().vline(
        rule_x,
        top.y..=top.y + height,
        Stroke::new(1.0, t.color.border),
    );
    action
}

/// The width of the column of choices beside the list: the form's label
/// column and a control wide enough for the longest scope.
const CHOICES_WIDTH: f32 = 340.0;
/// The tallest the body grows; past it the list scrolls.
const BODY_HEIGHT: f32 = 360.0;

/// Which parts, then what changes on them.
fn choices_column(
    ui: &mut Ui,
    dialog: &mut SelectionBulkEditDialogState,
    kinds: &[String],
    action: &mut SelectionBulkBodyAction,
) {
    egui::Frame::new()
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(CHOICES_WIDTH - 24.0);
            let mut rows = FormRows::in_ui(ui);
            rows.section("Parts");
            let scopes = SelectionBulkHierarchyScope::ALL.map(|scope| scope.label().to_owned());
            if let Some(index) = rows.select(
                "Scope",
                "selection-bulk-hierarchy-scope",
                dialog.filter.hierarchy_scope.label(),
                &scopes,
            ) && SelectionBulkHierarchyScope::ALL[index] != dialog.filter.hierarchy_scope
            {
                dialog.filter.hierarchy_scope = SelectionBulkHierarchyScope::ALL[index];
                *action = SelectionBulkBodyAction::FilterChanged;
            }
            let kind_options = std::iter::once(ANY_KIND.to_owned())
                .chain(kinds.iter().cloned())
                .collect::<Vec<_>>();
            let shown = if dialog.filter.kind.is_empty() {
                ANY_KIND
            } else {
                dialog.filter.kind.as_str()
            }
            .to_owned();
            if let Some(index) = rows.select("Kind", "selection-bulk-kind", &shown, &kind_options) {
                let kind = if index == 0 {
                    String::new()
                } else {
                    kind_options[index].clone()
                };
                if kind != dialog.filter.kind {
                    dialog.filter.kind = kind;
                    *action = SelectionBulkBodyAction::FilterChanged;
                }
            }
            if rows
                .text(
                    "Model or cell",
                    egui::Id::new("selection-bulk-model-cell"),
                    &mut dialog.filter.model_cell,
                    "Any",
                )
                .changed()
            {
                *action = SelectionBulkBodyAction::FilterChanged;
            }
            if rows
                .text(
                    "Where",
                    egui::Id::new("selection-bulk-where"),
                    &mut dialog.filter.current_property,
                    "value = 10k",
                )
                .changed()
            {
                *action = SelectionBulkBodyAction::FilterChanged;
            }
            rows.section("Change");
            let properties =
                BULK_PROPERTIES.map(|property| bulk_property_label(property).to_owned());
            if let Some(index) = rows.select(
                "Property",
                "selection-bulk-property",
                bulk_property_label(dialog.property),
                &properties,
            ) && BULK_PROPERTIES[index] != dialog.property
            {
                dialog.property = BULK_PROPERTIES[index];
                dialog.new_value.clear();
                *action = SelectionBulkBodyAction::PropertyChanged;
            }
            if new_value_control(&mut rows, dialog) {
                dialog.error = None;
            }
        });
}

/// What the Kind list offers first: every kind the scope holds.
const ANY_KIND: &str = "Any kind";

/// The word a new value is cleared to the inherited default with, as the
/// list says it.
const DEFAULT_WORD: &str = "Default";

/// The new value's control, as the property takes it: a list where the
/// property has a fixed set of values, a field where it is typed. Whether
/// the value changed.
fn new_value_control(rows: &mut FormRows<'_>, dialog: &mut SelectionBulkEditDialogState) -> bool {
    let before = dialog.new_value.clone();
    let label = "New value";
    match dialog.property {
        SelectionBulkProperty::ModelSection => {
            let options = std::iter::once(DEFAULT_WORD.to_owned())
                .chain(dialog.bound_sections.iter().cloned())
                .collect::<Vec<_>>();
            let shown = if dialog.new_value.is_empty() {
                "Choose a section"
            } else if means_default(dialog.property, &dialog.new_value) {
                DEFAULT_WORD
            } else {
                dialog.new_value.as_str()
            }
            .to_owned();
            if let Some(index) =
                rows.select(label, "selection-bulk-model-section", &shown, &options)
            {
                dialog.new_value = options[index].clone();
            }
        }
        SelectionBulkProperty::Display => {
            let modes = [
                ComponentDisplayMode::NameAndValue,
                ComponentDisplayMode::NameOnly,
                ComponentDisplayMode::ValueOnly,
                ComponentDisplayMode::Hidden,
                ComponentDisplayMode::Inherit,
            ]
            .map(|mode| mode.label().to_owned());
            let shown = dialog.new_value.clone();
            if let Some(index) = rows.select(label, "selection-bulk-display", &shown, &modes) {
                dialog.new_value = modes[index].clone();
            }
        }
        SelectionBulkProperty::ToleranceDistribution => {
            let options = std::iter::once(DEFAULT_WORD.to_owned())
                .chain(
                    ToleranceDistribution::ALL
                        .into_iter()
                        .map(|distribution| distribution.label().to_owned()),
                )
                .collect::<Vec<_>>();
            let shown = if means_default(dialog.property, &dialog.new_value) {
                DEFAULT_WORD
            } else {
                ToleranceDistribution::ALL
                    .into_iter()
                    .find(|distribution| distribution.keyword() == dialog.new_value)
                    .map_or("Choose a distribution", ToleranceDistribution::label)
            }
            .to_owned();
            if let Some(index) = rows.select(
                label,
                "selection-bulk-tolerance-distribution",
                &shown,
                &options,
            ) {
                dialog.new_value = match index {
                    0 => DEFAULT_WORD.to_owned(),
                    index => ToleranceDistribution::ALL[index - 1].keyword().to_owned(),
                };
            }
        }
        SelectionBulkProperty::Value
        | SelectionBulkProperty::Temperature
        | SelectionBulkProperty::Tolerance
        | SelectionBulkProperty::ParameterOverride
        | SelectionBulkProperty::Bom(_) => {
            let hint = match dialog.property {
                SelectionBulkProperty::Value => "",
                SelectionBulkProperty::Temperature => "27, or default",
                SelectionBulkProperty::Tolerance => "5%, or default",
                SelectionBulkProperty::ParameterOverride => "name = value",
                _ => "text, or default",
            };
            rows.text(
                label,
                egui::Id::new("selection-bulk-new-value"),
                &mut dialog.new_value,
                hint,
            );
        }
    }
    before != dialog.new_value
}

/// Every part in reach, grouped by the drawing it is in: its tick, its
/// name, what the property reads now and what Apply leaves it reading, or
/// why the property does not reach it.
fn parts_table(
    ui: &mut Ui,
    dialog: &mut SelectionBulkEditDialogState,
    rows: &[SelectionBulkRow],
    plan: &BulkPlan,
    action: &mut SelectionBulkBodyAction,
) {
    let tickable = |index: usize| !matches!(plan.rows[index], RowChange::Skipped(_));
    let ticked_of =
        (0..rows.len())
            .filter(|&index| tickable(index))
            .fold((0, 0), |(ticked, of), index| {
                (
                    ticked + usize::from(dialog.selected.contains(&rows[index].key)),
                    of + 1,
                )
            });
    // Three equal columns: a part behind its tick, what it reads, what it
    // will read.
    let text_w = ((ui.available_width() - table::scroll_room(ui)) / 3.0)
        .floor()
        .max(80.0);
    let columns = [
        Column::words("Part", text_w)
            .checks(CheckState::of(ticked_of.0, ticked_of.1))
            .unsortable(),
        Column::words("From", text_w).unsortable(),
        Column::words("To", text_w).unsortable(),
    ];
    let keys = rows
        .iter()
        .map(|row| RowKey::Text(format!("{}#{}", row.key.view_key, row.key.object_id)))
        .collect::<Vec<_>>();
    let mut groups = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if index == 0 || rows[index - 1].key.view_key != row.key.view_key {
            groups.push(Group::new(drawing_label(&row.key.view_key), index));
        }
    }
    // One drawing needs no head naming it.
    if groups.len() < 2 {
        groups.clear();
    }
    let response = DataTable::new("design.bulk-edit-parts", &columns, rows.len())
        .state(&mut dialog.table)
        .keys(&keys)
        .groups(&groups)
        .max_height(BODY_HEIGHT)
        .show(ui, |index| {
            let row = &rows[index];
            let ticked = dialog.selected.contains(&row.key);
            match &plan.rows[index] {
                // A lock where the tick would be: the property is not this
                // part's to take, and the last column says why.
                RowChange::Skipped(reason) => vec![
                    Cell::text(&row.object).icon(Icon::Lock).dimmed(),
                    Cell::absent(),
                    Cell::faint(reason),
                ],
                change => {
                    let (from, to) = match change {
                        RowChange::Changes(from, to) => (from, reading_cell(to)),
                        RowChange::Unchanged(from) => (from, Cell::faint("No change")),
                        _ => (change.from(), Cell::empty()),
                    };
                    vec![
                        Cell::text(&row.object).check(ticked),
                        reading_cell(from),
                        to,
                    ]
                }
            }
        });
    if let Some((index, on)) = response.checked
        && tickable(index)
    {
        if on {
            dialog.selected.insert(rows[index].key.clone());
        } else {
            dialog.selected.remove(&rows[index].key);
        }
        *action = SelectionBulkBodyAction::TicksChanged;
    }
    if let Some((_, on)) = response.checked_all {
        for (index, row) in rows.iter().enumerate() {
            if !tickable(index) {
                continue;
            }
            if on {
                dialog.selected.insert(row.key.clone());
            } else {
                dialog.selected.remove(&row.key);
            }
        }
        *action = SelectionBulkBodyAction::TicksChanged;
    }
}

/// A reading in its cell: a held value in mono, an inherited one in the
/// faint register, nothing at all as a dash.
fn reading_cell(reading: &Reading) -> Cell {
    match reading {
        Reading::Held(value) => Cell::code(value),
        Reading::Inherited => Cell::faint("default"),
        Reading::Empty => Cell::absent(),
    }
}

/// A drawing as a group head names it: its cell, and its view when that is
/// not the schematic.
fn drawing_label(key: &str) -> String {
    let mut segments = key.split('/');
    let (_, cell, view) = (segments.next(), segments.next(), segments.next());
    match (cell, view) {
        (Some(cell), Some(view)) if !view.eq_ignore_ascii_case("schematic") => {
            format!("{cell} \u{00b7} {view}")
        }
        (Some(cell), _) => cell.to_owned(),
        _ => key.to_owned(),
    }
}

/// Whether `property` reaches the netlist, so that an edit of it changes
/// what the enabled analyses compute.
const fn changes_the_circuit(property: SelectionBulkProperty) -> bool {
    !matches!(
        property,
        SelectionBulkProperty::Display | SelectionBulkProperty::Bom(_)
    )
}

/// Whether `value` asks for the inherited default: the word itself, or for
/// a parameter, `name = default`.
fn means_default(property: SelectionBulkProperty, value: &str) -> bool {
    let value = if property == SelectionBulkProperty::ParameterOverride {
        value.split_once('=').map_or("", |(_, value)| value)
    } else {
        value
    };
    value.trim().eq_ignore_ascii_case(DEFAULT_WORD)
}

/// The value and the way Apply writes it: `default` clears the property to
/// what the part inherits, anything else is set as typed.
fn effective_change(
    property: SelectionBulkProperty,
    value: &str,
) -> (String, SelectionBulkUnsetBehavior) {
    if !means_default(property, value) {
        return (
            value.to_owned(),
            SelectionBulkUnsetBehavior::SetExplicitValue,
        );
    }
    let value = if property == SelectionBulkProperty::ParameterOverride {
        value
            .split_once('=')
            .map(|(key, _)| format!("{}=", key.trim()))
            .unwrap_or_default()
    } else {
        String::new()
    };
    (value, SelectionBulkUnsetBehavior::RestoreInheritedValue)
}

const NO_BOUND_SECTIONS: &str = "No model section is defined by every bound library.";

/// Why Apply is waiting on the value, or `None` once there is one to apply.
fn missing_value_reason(dialog: &SelectionBulkEditDialogState) -> Option<&'static str> {
    if !dialog.new_value.trim().is_empty() {
        return None;
    }
    Some(match dialog.property {
        SelectionBulkProperty::ModelSection if dialog.bound_sections.is_empty() => {
            NO_BOUND_SECTIONS
        }
        SelectionBulkProperty::ModelSection => "Choose a section to apply",
        _ => "Enter a new value to apply",
    })
}

/// Re-reads the sections the ticked parts can take, and lets go of a chosen
/// section that one of them no longer has.
fn refresh_bound_sections(
    dialog: &mut SelectionBulkEditDialogState,
    model: &Model,
    rows: &[SelectionBulkRow],
) {
    dialog.bound_sections = bound_library_sections(model, rows, &dialog.selected);
    if dialog.property == SelectionBulkProperty::ModelSection
        && !dialog.new_value.is_empty()
        && !dialog
            .bound_sections
            .iter()
            .any(|section| section.eq_ignore_ascii_case(&dialog.new_value))
    {
        dialog.new_value.clear();
    }
}

/// The sections every ticked part's model library defines, once each.
///
/// A section is written to every ticked part, so it is offered only when
/// each of their libraries has it, as Virtuoso offers only the sections of
/// the library being edited. A part a section cannot reach (a block, a part
/// with no model library) is skipped by the edit, so it narrows nothing.
/// With nothing ticked, the listed parts stand in for the ticks. Read from
/// the same library records Models ▸ Corners & sections lists: the sections
/// each library's corners bind, and the sections its model metadata
/// declares.
fn bound_library_sections(
    model: &Model,
    rows: &[SelectionBulkRow],
    selected: &BTreeSet<SelectionBulkRowKey>,
) -> Vec<String> {
    // A row of a block below is read from that block's document: part ids
    // are per document, so the cell in front may hold an unrelated part
    // under the same id.
    let active = model.workspace.content.active_schematic_reference().key();
    let reached = |row: &SelectionBulkRow| {
        row_part(model, &active, row).filter(|component| {
            row.editable()
                && property_out_of_reach(model, component, SelectionBulkProperty::ModelSection)
                    .is_none()
        })
    };
    let mut parts = rows
        .iter()
        .filter(|row| selected.contains(&row.key))
        .filter_map(reached)
        .collect::<Vec<_>>();
    if parts.is_empty() {
        parts = rows.iter().filter_map(reached).collect();
    }
    let libraries = parts
        .into_iter()
        .filter_map(|component| component.library_cell.as_ref())
        .map(|binding| binding.library.as_str())
        .collect::<BTreeSet<_>>();
    let mut common: Option<Vec<String>> = None;
    for name in libraries {
        let mut sections = model
            .model_library_manager
            .get_library(name)
            .map(|library| {
                library
                    .corners
                    .values()
                    .flat_map(|corner| corner.effective_section_bindings())
                    .map(|binding| binding.section)
                    .chain(
                        library
                            .model_definition_metadata
                            .values()
                            .flat_map(|metadata| metadata.sections.iter())
                            .map(|section| section.name.clone()),
                    )
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        sections.retain(|section| !section.trim().is_empty());
        common = Some(match common {
            None => sections,
            Some(mut kept) => {
                kept.retain(|section| {
                    sections
                        .iter()
                        .any(|other| other.eq_ignore_ascii_case(section))
                });
                kept
            }
        });
    }
    let mut sections = common.unwrap_or_default();
    sections.sort_by_key(|section| section.to_ascii_lowercase());
    sections.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    sections
}

/// The cell views placed below the one in front, each once, nearest first:
/// the blocks its instances descend into, then theirs. Only cell views the
/// project holds are reached; a block that places itself is not reached
/// twice.
fn blocks_below(model: &Model, active_key: &str) -> Vec<String> {
    let buffers = &model.workspace.content.schematic_buffers;
    let mut seen = HashSet::from([active_key.to_ascii_lowercase()]);
    let mut below = Vec::new();
    let mut document = Some(model.schematic.document());
    let mut next = 0;
    while let Some(current) = document {
        for binding in current
            .components
            .iter()
            .filter_map(|component| component.library_cell.as_ref())
        {
            let key =
                crate::state::CellViewRef::new(&binding.library, &binding.cell, &binding.view)
                    .key();
            if buffers.contains_key(&key) && seen.insert(key.to_ascii_lowercase()) {
                below.push(key);
            }
        }
        document = below
            .get(next)
            .and_then(|key| buffers.get(key))
            .map(|buffer| buffer.document());
        next += 1;
    }
    below
}

/// Whether an edit may reach the cell view held under `key`: the project is
/// open for writing and the cell's library is not read-only, as Find
/// decides for a replacement.
fn cell_view_writable(model: &Model, key: &str) -> bool {
    let library = key.split('/').next().unwrap_or_default();
    !model.safe_mode.project_read_only()
        && !model
            .library_manager
            .get_library(library)
            .is_some_and(|library| library.read_only)
}

/// The cell view a row key names, as `library/cell/view`.
fn cell_view_of(key: &str) -> Option<crate::state::CellViewRef> {
    let mut parts = key.rsplitn(3, '/');
    let view = parts.next()?;
    let cell = parts.next()?;
    let library = parts.next()?;
    Some(crate::state::CellViewRef::new(library, cell, view))
}

/// The document a row of `view_key` is read from: the canvas's own for the
/// cell view in front, its held buffer otherwise.
fn row_document<'a>(
    model: &'a Model,
    active_key: &str,
    view_key: &str,
) -> Option<&'a rspice_design::schematic::document::SchematicDocument> {
    if view_key.eq_ignore_ascii_case(active_key) {
        Some(model.schematic.document())
    } else {
        model
            .workspace
            .content
            .schematic_buffers
            .get(view_key)
            .map(|buffer| buffer.document())
    }
}

/// The part a row lists, read from its own drawing.
fn row_part<'a>(
    model: &'a Model,
    active_key: &str,
    row: &SelectionBulkRow,
) -> Option<&'a Component> {
    row_document(model, active_key, &row.key.view_key)?
        .components
        .iter()
        .find(|component| component.id == row.key.object_id)
}

fn build_rows(model: &Model, filter: &SelectionBulkFilter) -> Vec<SelectionBulkRow> {
    build_rows_and_kinds(model, filter).0
}

/// The rows the filter finds, and every kind of part they hold whichever
/// kind is chosen, which the Kind list offers.
fn build_rows_and_kinds(
    model: &Model,
    filter: &SelectionBulkFilter,
) -> (Vec<SelectionBulkRow>, Vec<String>) {
    let active_key = model.workspace.content.active_schematic_reference().key();
    let buffers = &model.workspace.content.schematic_buffers;
    let mut drawings = vec![(active_key.clone(), model.schematic.document(), true)];
    let others = match filter.hierarchy_scope {
        SelectionBulkHierarchyScope::CellAndBlocksBelow => blocks_below(model, &active_key),
        SelectionBulkHierarchyScope::CurrentSheet => Vec::new(),
        SelectionBulkHierarchyScope::CompleteProject => buffers
            .keys()
            .filter(|key| !key.eq_ignore_ascii_case(&active_key))
            .cloned()
            .collect(),
    };
    for key in others {
        if let Some(schematic) = buffers.get(&key) {
            let writable = cell_view_writable(model, &key);
            drawings.push((key, schematic.document(), writable));
        }
    }
    let design_management = &model.workspace.content.design_management;
    let active_sheet = (filter.hierarchy_scope == SelectionBulkHierarchyScope::CurrentSheet)
        .then(|| {
            design_management
                .sheet_catalog(&active_key)
                .and_then(|catalog| catalog.active_sheet_id())
        })
        .flatten();
    let mut rows = Vec::new();
    for (view_key, schematic, writable) in drawings {
        append_buffer_rows(
            &mut rows,
            &view_key,
            schematic,
            writable,
            filter,
            active_sheet,
            design_management,
        );
    }
    let mut kinds = rows.iter().map(|row| row.kind.clone()).collect::<Vec<_>>();
    kinds.sort_unstable();
    kinds.dedup();
    if !filter.kind.is_empty() {
        rows.retain(|row| row.kind.eq_ignore_ascii_case(&filter.kind));
    }
    // The drawing in front first, then the others by name; in each, the
    // parts in reading order, R2 before R10.
    rows.sort_by(|left, right| {
        let in_front = |row: &SelectionBulkRow| !row.key.view_key.eq_ignore_ascii_case(&active_key);
        in_front(left)
            .cmp(&in_front(right))
            .then_with(|| left.key.view_key.cmp(&right.key.view_key))
            .then_with(|| name_order(&left.object, &right.object))
            .then_with(|| left.key.cmp(&right.key))
    });
    (rows, kinds)
}

/// Part names in reading order: by the letters before a trailing number,
/// then by that number, so X2 comes before X10.
fn name_order(left: &str, right: &str) -> std::cmp::Ordering {
    let split = |name: &str| {
        let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        let (prefix, number) = name.split_at(name.len() - digits);
        (prefix.to_ascii_lowercase(), number.parse::<u64>().ok())
    };
    let (left_prefix, left_number) = split(left);
    let (right_prefix, right_number) = split(right);
    left_prefix
        .cmp(&right_prefix)
        .then_with(|| left_number.cmp(&right_number))
        .then_with(|| left.cmp(right))
}

/// The parts of one drawing the filter finds. A ground symbol or a port is
/// not a part: nothing here edits it.
fn append_buffer_rows(
    rows: &mut Vec<SelectionBulkRow>,
    view_key: &str,
    schematic: &rspice_design::schematic::document::SchematicDocument,
    writable: bool,
    filter: &SelectionBulkFilter,
    active_sheet: Option<crate::state::SheetId>,
    design_management: &crate::state::DesignManagementCatalog,
) {
    for component in &schematic.components {
        if matches!(component.kind, ComponentType::Ground | ComponentType::Port)
            || active_sheet.is_some_and(|sheet| {
                design_management.sheet_for_object_or_active(view_key, component.id) != Some(sheet)
            })
            || !component_matches_model_cell(component, &filter.model_cell)
            || !component_matches_current_property(component, &filter.current_property)
        {
            continue;
        }
        let kind = component.kind_name().into_owned();
        rows.push(SelectionBulkRow {
            key: SelectionBulkRowKey {
                view_key: view_key.to_owned(),
                object_id: component.id,
            },
            object: if component.name.is_empty() {
                format!("{kind} #{}", component.id)
            } else {
                component.name.clone()
            },
            kind,
            lock: (!writable).then(|| "Read-only library".to_owned()),
        });
    }
}

fn component_matches_model_cell(component: &Component, pattern: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return true;
    }
    let mut candidates = vec![component.kind_name().into_owned(), component.value.clone()];
    if let Some(binding) = component.library_cell.as_ref() {
        candidates.push(binding.cell.clone());
        candidates.push(format!(
            "{}/{}/{}",
            binding.library, binding.cell, binding.view
        ));
    }
    candidates
        .iter()
        .any(|candidate| wildcard_match(pattern, candidate))
}

fn component_matches_current_property(component: &Component, expression: &str) -> bool {
    let expression = expression.trim();
    if expression.is_empty() {
        return true;
    }
    let (key, expected) = expression
        .split_once('=')
        .map(|(key, expected)| (key.trim(), Some(expected.trim())))
        .unwrap_or((expression, None));
    let value = component_named_property(component, key);
    match (value, expected) {
        (Some(_), None) => true,
        (Some(value), Some(expected)) => wildcard_match(expected, &value),
        (None, _) => false,
    }
}

fn component_named_property(component: &Component, name: &str) -> Option<String> {
    let name = name.trim().to_ascii_lowercase().replace(['_', '-'], " ");
    match name.as_str() {
        "section" | "model section" => component
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_section.clone())
            .or_else(|| Some("default".to_owned())),
        "display" => Some(component.display_mode.label().to_owned()),
        "model" | "cell" => component
            .library_cell
            .as_ref()
            .map(|binding| binding.cell.clone())
            .or_else(|| Some(component.value.clone())),
        "value" => Some(component.value.clone()),
        "name" | "part" => Some(component.name.clone()),
        other => match BomField::ALL
            .into_iter()
            .find(|field| field.label().eq_ignore_ascii_case(other))
        {
            Some(field) => Some(component.bom.get(field).to_owned()),
            None => parse_replacement_parameters_strict(&component.params)
                .ok()
                .and_then(|parameters| parameters.get(other).cloned()),
        },
    }
}

/// Whether `candidate` matches `pattern`, ignoring case: exactly, unless the
/// pattern holds a `*`, which stands for any run of characters. `value = 1k`
/// finds 1k and not 5.1k; `R*0` finds R100, `*0` anything ending in 0.
fn wildcard_match(pattern: &str, candidate: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let candidate = candidate.to_ascii_lowercase();
    if pattern.is_empty() {
        return true;
    }
    let mut pieces = pattern.split('*');
    let head = pieces.next().unwrap_or_default();
    let Some(mut rest) = candidate.strip_prefix(head) else {
        return false;
    };
    let pieces = pieces.collect::<Vec<_>>();
    let Some((tail, middle)) = pieces.split_last() else {
        // No `*`: the whole text is the pattern.
        return rest.is_empty();
    };
    // Each middle piece at its first place after the last; the tail is held
    // to the end, so a later occurrence of it is the one that counts.
    for piece in middle {
        let Some(position) = rest.find(piece) else {
            return false;
        };
        rest = &rest[position + piece.len()..];
    }
    rest.ends_with(tail)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
