//! Filtered selection and atomic schematic bulk editing.
//!
//! Queries reach the cell view in front, the blocks below it, one sheet or
//! the whole project, and an edit reaches every writable cell view its ticked
//! rows are in. A commit preflights every selected target, validates its
//! frozen document authority, and publishes all component changes as one
//! undo step: the cell view's own step when the edit stays in front, one
//! project step when it reaches other cell views.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use egui::{Align, Context, Layout, Margin, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_design::properties::component::parameter_field;
use rspice_design::properties::field_edit::field_text;
use rspice_design::schematic::owned::ByOthers;
use rspice_design::schematic::tolerance::{DISTRIBUTION_KEY, TOLERANCE_KEY};
use rspice_design::schematic::tolerance::{ToleranceDistribution, supports_tolerance};
use rspice_design::stimulus_library::follow::Drive;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_design::stimulus_library::ownership;
use rspice_ui_kit::icons::Icon;
use rspice_ui_kit::widgets::table::{
    self, Cell, Column, DataTable, Group, RowKey, TableState, Tone,
};
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

use super::bulk_filter::{
    SelectionBulkFilter, SelectionBulkFilterSession, SelectionBulkHierarchyScope,
};
use crate::state::bulk_edit::{SelectionBulkProperty, SelectionBulkUnsetBehavior};
use crate::state::bulk_edit::{mutate_component, parameter_key_from_filter, validate_bulk_value};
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

use crate::properties::PropertyEditorSchema;
use crate::workbench::app::SchematicEditAuthority;
use crate::workbench::app::actions::property_edit::FieldReader;
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app::dialogs::find_replace::drawings_stamp;
use crate::workbench::app_state::Model;
use crate::workbench::design::navigator::hierarchy_tree::sheets_stamp;
use crate::workbench::state::WorkbenchSession;

pub const TITLE: &str = "Bulk edit";
pub const PRIMARY: &str = "Apply";
const UNDO_STEP: &str = "Bulk edit schematic properties";

const BULK_PROPERTIES: [SelectionBulkProperty; 6] = [
    SelectionBulkProperty::Value,
    SelectionBulkProperty::Temperature,
    SelectionBulkProperty::Tolerance,
    SelectionBulkProperty::ToleranceDistribution,
    SelectionBulkProperty::Display,
    SelectionBulkProperty::ParameterOverride,
];

const fn bulk_property_label(value: SelectionBulkProperty) -> &'static str {
    match value {
        SelectionBulkProperty::Value => "Value",
        SelectionBulkProperty::Temperature => "Temperature",
        SelectionBulkProperty::Tolerance => "Tolerance",
        SelectionBulkProperty::ToleranceDistribution => "Tolerance distribution",
        SelectionBulkProperty::Display => "Display",
        SelectionBulkProperty::ParameterOverride => "Parameter override",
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
    /// The stamp of the drawing in front as it was captured.
    active_stamp: u64,
    design_management_revision: u64,
    /// Every other drawing by its key, with its stamp, its document and what
    /// others did to it.
    project_buffers: Vec<(String, u64, SchematicSnapshot, ByOthers)>,
}

/// The revision of what the project says of its drawings, without the steps
/// that others took by drawing on them.
fn own_design_management_revision(model: &Model) -> u64 {
    let content = &model.workspace.content;
    let in_front = content.active_schematic_reference().key();
    let elsewhere: u64 = (content.schematic_buffers.iter())
        .filter(|(key, _)| !key.eq_ignore_ascii_case(&in_front))
        .map(|(_, drawing)| drawing.by_others().pages)
        .sum();
    let by_others = elsewhere + model.schematic.by_others().pages;
    content.design_management.revision().wrapping_sub(by_others)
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
                    schematic.content_stamp(),
                    SchematicSnapshot::capture(schematic.document()),
                    schematic.by_others(),
                )
            })
            .collect::<Vec<_>>();
        project_buffers.sort_by(|(left, ..), (right, ..)| left.cmp(right));
        Self {
            active: SchematicEditAuthority::capture(model),
            active_key,
            active_stamp: model.schematic.editor_ref().design.content_stamp(),
            design_management_revision: own_design_management_revision(model),
            project_buffers,
        }
    }

    /// What changed under the open dialog. It is asked every frame, so a
    /// drawing is compared only where its stamp says that it was written.
    fn stale_reason(&self, model: &Model) -> Option<String> {
        let reopen = |reason: &str| format!("{reason}. Close Bulk edit and open it again.");
        let current = crate::workbench::app::schematic_editor_request_source(model);
        if self.active.source.design_epoch != current.design_epoch {
            return Some(reopen("The design document changed"));
        }
        if self.active.source.document_epoch != current.document_epoch {
            return Some(reopen("The active schematic buffer changed"));
        }
        let drawn = model.schematic.editor_ref().design.content_stamp();
        if self.active.source.topology_version != current.topology_version
            || (self.active_stamp != drawn && !self.active.drawing_stands(model))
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
        if self.design_management_revision != own_design_management_revision(model) {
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
        for (key, stamp, expected, by_others) in &self.project_buffers {
            let Some(live) = model.workspace.content.schematic_buffers.get(key) else {
                return Some(reopen("A project schematic was closed"));
            };
            if *stamp != live.content_stamp()
                && *by_others == live.by_others()
                && !expected.is_equal_document(live.document())
            {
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
    authority: Option<SelectionBulkEditAuthority>,
    pub(crate) error: Option<String>,
    table: TableState,
    /// What the filter finds, with what it was found in.
    listed: Option<(RowsRead, Arc<ListedRows>)>,
    /// What Apply would do, with what it was worked out from.
    planned: Option<(PlanRead, Arc<BulkPlan>)>,
}

/// Everything the rows are read from. Equal reads give equal rows.
#[derive(Debug, Clone, PartialEq)]
struct RowsRead {
    front: String,
    drawings: u64,
    sheets: u64,
    catalog: u64,
    stimuli: u64,
    read_only: bool,
    filter: SelectionBulkFilter,
}

/// The rows the filter finds, as the list draws them.
#[derive(Debug, Default)]
struct ListedRows {
    rows: Vec<SelectionBulkRow>,
    /// Every kind of part in reach, whichever kind is chosen.
    kinds: Vec<String>,
    /// Each row's key in the table.
    keys: Vec<RowKey>,
    /// Each drawing's name with its first row, where there are several.
    groups: Vec<(String, usize)>,
}

impl ListedRows {
    fn of(model: &Model, filter: &SelectionBulkFilter) -> Self {
        let (rows, kinds) = build_rows_and_kinds(model, filter);
        let mut groups = rows
            .iter()
            .enumerate()
            .filter(|(index, row)| *index == 0 || rows[index - 1].key.view_key != row.key.view_key)
            .map(|(index, row)| (drawing_label(&row.key.view_key), index))
            .collect::<Vec<_>>();
        // One drawing needs no head naming it.
        if groups.len() < 2 {
            groups.clear();
        }
        Self {
            keys: rows
                .iter()
                .map(|row| RowKey::Text(format!("{}#{}", row.key.view_key, row.key.object_id)))
                .collect(),
            groups,
            rows,
            kinds,
        }
    }
}

/// Everything a plan is worked out from beside the rows it is for.
#[derive(Debug, Clone)]
struct PlanRead {
    listed: Arc<ListedRows>,
    selected: BTreeSet<SelectionBulkRowKey>,
    property: SelectionBulkProperty,
    new_value: String,
    locale: UiNumberLocale,
    policy: QuantityPresentationPolicy,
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
    // Parts were selected to be edited: a filter left from another edit would
    // hide them.
    let filter = if model
        .schematic
        .session
        .editor
        .selection
        .components
        .is_empty()
    {
        filters.active.clone()
    } else {
        SelectionBulkFilter::default()
    };
    let authority = SelectionBulkEditAuthority::capture(model);
    let property = SelectionBulkProperty::default();
    let rows = build_rows(model, &filter);
    let selected = selected_rows(model, &rows);
    // Nothing is proposed: the value is the user's to choose, and Apply
    // waits for it.
    *dialog = SelectionBulkEditDialogState {
        open: true,
        filter,
        selected,
        property,
        new_value: String::new(),
        authority: Some(authority),
        error: None,
        table: TableState::default(),
        listed: None,
        planned: None,
    };
}

/// The rows of the open form, which asks every frame: they are read again
/// only once something they are read from changes.
fn shown_rows(dialog: &mut SelectionBulkEditDialogState, model: &Model) -> Arc<ListedRows> {
    let content = &model.workspace.content;
    let read = RowsRead {
        front: content.active_schematic_reference().key(),
        drawings: drawings_stamp(model),
        sheets: sheets_stamp(model),
        catalog: model.library_manager.catalog().stamp(),
        stimuli: content.stimulus_library.stamp(),
        read_only: model.safe_mode.project_read_only(),
        filter: dialog.filter.clone(),
    };
    match &dialog.listed {
        Some((held, listed)) if *held == read => Arc::clone(listed),
        _ => {
            let listed = Arc::new(ListedRows::of(model, &dialog.filter));
            dialog.listed = Some((read, Arc::clone(&listed)));
            listed
        }
    }
}

/// [`plan_rows`] for the open form, which asks every frame: each ticked part
/// is edited again only once something that decides the plan changes.
fn shown_plan(
    dialog: &mut SelectionBulkEditDialogState,
    model: &Model,
    reader: FieldReader<'_>,
    listed: &Arc<ListedRows>,
) -> Arc<BulkPlan> {
    let policy = model.preferences.quantity_presentation_policy();
    if let Some((read, plan)) = &dialog.planned
        && Arc::ptr_eq(&read.listed, listed)
        && read.property == dialog.property
        && read.new_value == dialog.new_value
        && read.locale == reader.locale
        && read.policy == policy
        && read.selected == dialog.selected
    {
        return Arc::clone(plan);
    }
    let plan = Arc::new(plan_rows(
        model,
        reader,
        &listed.rows,
        &dialog.selected,
        dialog.property,
        &dialog.new_value,
        &dialog.filter.current_property,
    ));
    let read = PlanRead {
        listed: Arc::clone(listed),
        selected: dialog.selected.clone(),
        property: dialog.property,
        new_value: dialog.new_value.clone(),
        locale: reader.locale,
        policy,
    };
    dialog.planned = Some((read, Arc::clone(&plan)));
    plan
}

pub fn render_selection_bulk_edit_dialog(
    bulk_edit: &mut SelectionBulkEditDialogState,
    filters: &mut SelectionBulkFilterSession,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    registry: &PropertyEditorSchema,
    ctx: &Context,
) {
    if !bulk_edit.open {
        return;
    }
    let reader = FieldReader {
        registry,
        locale: workbench.number_locale,
    };
    let listed = shown_rows(bulk_edit, model);
    let plan = shown_plan(bulk_edit, model, reader, &listed);
    let stale = bulk_edit
        .authority
        .as_ref()
        .and_then(|authority| authority.stale_reason(model));
    let write_allowed = !model.schematic_edit_read_only();
    let primary_enabled =
        write_allowed && stale.is_none() && plan.error.is_none() && plan.changed() > 0;
    let (hint, tone) = plan_hint(bulk_edit, &plan);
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
        action = selection_bulk_body(ui, &mut *bulk_edit, &listed, &plan);
        None
    });
    handle_selection_bulk_body_action(bulk_edit, filters, model, action);

    match choice {
        DialogChoice::Primary => {
            if let Err(error) = commit_selection_bulk_edit(bulk_edit, model, workbench, registry) {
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
            if action == SelectionBulkBodyAction::PropertyChanged
                && bulk_edit.property == SelectionBulkProperty::Display
            {
                let rows = build_rows(model, &bulk_edit.filter);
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

/// After the filter changed: what it finds is ticked.
fn tick_what_the_filter_finds(bulk_edit: &mut SelectionBulkEditDialogState, model: &Model) {
    let rows = build_rows(model, &bulk_edit.filter);
    bulk_edit.selected = rows
        .iter()
        .filter(|row| row.editable())
        .map(|row| row.key.clone())
        .collect();
    bulk_edit.error = None;
    bulk_edit.authority = Some(SelectionBulkEditAuthority::capture(model));
}

fn commit_selection_bulk_edit(
    bulk_edit: &mut SelectionBulkEditDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    registry: &PropertyEditorSchema,
) -> Result<(), String> {
    let dialog = &*bulk_edit;
    let authority = dialog
        .authority
        .as_ref()
        .ok_or_else(|| "Bulk-edit document authority is missing.".to_owned())?;
    authority.validate_commit(model)?;
    let rows = build_rows(model, &dialog.filter);
    let reader = FieldReader {
        registry,
        locale: workbench.number_locale,
    };
    let plan = plan_rows(
        model,
        reader,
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
        let pairs = edits.into_values().flatten().collect::<Vec<_>>();
        let ids = pairs.iter().map(|(part, _)| part.id).collect::<Vec<_>>();
        let changed = model.replace_components(pairs, UNDO_STEP)?;
        let selection = &mut model.schematic.session.editor.selection;
        selection.clear();
        for id in ids {
            selection.select_component(id);
        }
        changed
    } else {
        let edits = edits
            .into_iter()
            .map(|(key, pairs)| {
                cell_view_of(&key)
                    .map(|reference| (reference, pairs))
                    .ok_or_else(|| format!("{key} is not a cell view."))
            })
            .collect::<Result<Vec<_>, String>>()?;
        model.replace_components_across_cell_views(&edits, UNDO_STEP)?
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
    let mut said = if changes_the_circuit(dialog.property) && analyses > 0 {
        format!(
            "{changed}; {analyses} enabled analys{} affected.",
            if analyses == 1 { "is" } else { "es" },
        )
    } else {
        format!("{changed}.")
    };
    if let Some(moved) = model.notices.take_remark() {
        said.push_str(&format!(" {moved}"));
    }
    workbench.prompt(said);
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
    /// The ticked part keeps what it reads, for the reason its field refuses
    /// the new value.
    Refused(Reading, String),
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
            Self::Refused(from, _)
            | Self::Stays(from)
            | Self::Unchanged(from)
            | Self::Changes(from, _) => from,
        }
    }
}

/// What Apply would do, worked out from the rows, the ticks and the new
/// value: each row's change, in the rows' order, and the edits by cell view.
#[derive(Debug, Clone, Default)]
struct BulkPlan {
    rows: Vec<RowChange>,
    edits: BTreeMap<String, Vec<(Component, Component)>>,
    /// How many of the rows the property reaches, and how many of those are
    /// ticked.
    reached: usize,
    ticked: usize,
    /// Why the new value is refused for every part alike.
    error: Option<String>,
}

impl BulkPlan {
    fn changed(&self) -> usize {
        self.edits.values().map(Vec::len).sum()
    }

    fn refused(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row, RowChange::Refused(..)))
            .count()
    }

    fn skipped(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row, RowChange::Skipped(_)))
            .count()
            + self.refused()
    }
}

/// Each row's change and the edits Apply writes. A part the property does
/// not reach is skipped with the reason; a ticked part whose edit is refused
/// keeps what it has, and the others still change.
fn plan_rows(
    model: &Model,
    reader: FieldReader<'_>,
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
            .or_else(|| {
                let stimuli = &model.workspace.content.stimulus_library;
                driven_by_a_stimulus(stimuli, component, property, reading_key.as_deref())
            })
            .or_else(|| property_out_of_reach(component, property).map(str::to_owned))
        {
            plan.rows.push(RowChange::Skipped(reason));
            continue;
        }
        plan.reached += 1;
        let ticked = selected.contains(&row.key);
        plan.ticked += usize::from(ticked);
        let from = reading(component, property, reading_key.as_deref());
        let Ok(normalized) = normalized.as_deref() else {
            plan.rows.push(RowChange::Stays(from));
            continue;
        };
        if !ticked {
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
            &|part, edits| reader.edited(model, part, edits),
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
            Err(error) => plan.rows.push(RowChange::Refused(from, error)),
        }
    }
    plan
}

/// The stimulus that sets `property` of `component`, in a few words, or
/// `None` where the part's own value counts. What a source drives comes from
/// the stimulus it follows, whatever its own fields hold; `key` is the
/// parameter an override names.
fn driven_by_a_stimulus(
    stimuli: &StimulusLibrary,
    component: &Component,
    property: SelectionBulkProperty,
    key: Option<&str>,
) -> Option<String> {
    let owned = match property {
        SelectionBulkProperty::Value => true,
        SelectionBulkProperty::ParameterOverride => key.is_some_and(|key| {
            !key.eq_ignore_ascii_case("m") && ownership::owner(key) == ownership::Owner::Stimulus
        }),
        _ => false,
    };
    if !owned {
        return None;
    }
    match stimuli.drive_of(component) {
        Drive::Local => None,
        Drive::Follows(stimulus) => Some(format!("Follows stimulus {}", stimulus.name())),
        Drive::Missing(_) => Some("Follows a deleted stimulus".to_owned()),
    }
}

/// Why `property` does not reach `component` though its drawing can be
/// edited, in a few words, or `None` when it does.
fn property_out_of_reach(
    component: &Component,
    property: SelectionBulkProperty,
) -> Option<&'static str> {
    match property {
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
        let text = field_text(component, parameter_field(component.kind, key));
        if text.is_empty() {
            Reading::Inherited
        } else {
            Reading::Held(text)
        }
    };
    match property {
        SelectionBulkProperty::Value => held(&component.value),
        SelectionBulkProperty::Temperature => parameter("temp"),
        SelectionBulkProperty::Tolerance => parameter(TOLERANCE_KEY),
        SelectionBulkProperty::ToleranceDistribution => parameter(DISTRIBUTION_KEY),
        SelectionBulkProperty::Display => match component.display_mode {
            ComponentDisplayMode::Inherit => Reading::Inherited,
            mode => Reading::Held(mode.label().to_owned()),
        },
        SelectionBulkProperty::ParameterOverride => key.map_or(Reading::Empty, parameter),
    }
}

/// The line under the content: what Apply would do, or what it waits on.
fn plan_hint(dialog: &SelectionBulkEditDialogState, plan: &BulkPlan) -> (String, DialogHintTone) {
    if let Some(reason) = missing_value_reason(dialog) {
        return (reason.to_owned(), DialogHintTone::Neutral);
    }
    if let Some(error) = &plan.error {
        return (error.clone(), DialogHintTone::Error);
    }
    let changed = plan.changed();
    let line = if plan.ticked == 0 && changed == 0 {
        "Tick the parts to change.".to_owned()
    } else if changed == 0 && plan.refused() > 0 {
        "No ticked part changes.".to_owned()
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
    listed: &ListedRows,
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
    choices_column(&mut left, dialog, &listed.kinds, &mut action);
    let rule_x = top.x + CHOICES_WIDTH;
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(
                pos2(rule_x + 1.0, top.y),
                vec2((width - CHOICES_WIDTH - 1.0).max(0.0), BODY_HEIGHT),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    parts_table(&mut right, dialog, listed, plan, &mut action);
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
        | SelectionBulkProperty::ParameterOverride => {
            let hint = match dialog.property {
                SelectionBulkProperty::Temperature => "27, or default",
                SelectionBulkProperty::Tolerance => "5%, or default",
                SelectionBulkProperty::ParameterOverride => "name = value",
                _ => "",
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
    listed: &ListedRows,
    plan: &BulkPlan,
    action: &mut SelectionBulkBodyAction,
) {
    let rows = &listed.rows;
    let tickable = |index: usize| !matches!(plan.rows[index], RowChange::Skipped(_));
    // Three equal columns: a part behind its tick, what it reads, what it
    // will read.
    let text_w = ((ui.available_width() - table::scroll_room(ui)) / 3.0)
        .floor()
        .max(80.0);
    let columns = [
        Column::words("Part", text_w)
            .checks(CheckState::of(plan.ticked, plan.reached))
            .unsortable(),
        Column::words("From", text_w).unsortable(),
        Column::words("To", text_w).unsortable(),
    ];
    let groups = listed
        .groups
        .iter()
        .map(|(drawing, first)| Group::new(drawing.clone(), *first))
        .collect::<Vec<_>>();
    let response = DataTable::new("design.bulk-edit-parts", &columns, rows.len())
        .state(&mut dialog.table)
        .keys(&listed.keys)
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
                        RowChange::Refused(from, reason) => {
                            (from, Cell::text(reason).toned(Tone::Error))
                        }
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
    !matches!(property, SelectionBulkProperty::Display)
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

/// Why Apply is waiting on the value, or `None` once there is one to apply.
fn missing_value_reason(dialog: &SelectionBulkEditDialogState) -> Option<&'static str> {
    dialog
        .new_value
        .trim()
        .is_empty()
        .then_some("Enter a new value to apply")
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

/// Whether an edit may reach the cell view held under `key`, as Find decides
/// for a replacement.
fn cell_view_writable(model: &Model, key: &str) -> bool {
    crate::state::CellViewRef::from_key(key).is_some_and(|view| !model.drawing_read_only(&view))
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
    let stimuli = &model.workspace.content.stimulus_library;
    for (view_key, schematic, writable) in drawings {
        append_buffer_rows(
            &mut rows,
            &view_key,
            schematic,
            writable,
            filter,
            active_sheet,
            design_management,
            stimuli,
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
/// not a part: nothing here edits it. A source is found by what it drives,
/// from the stimulus it follows where it follows one.
#[expect(
    clippy::too_many_arguments,
    reason = "one drawing, what the filter asks of it and the two stores it reads"
)]
fn append_buffer_rows(
    rows: &mut Vec<SelectionBulkRow>,
    view_key: &str,
    schematic: &rspice_design::schematic::document::SchematicDocument,
    writable: bool,
    filter: &SelectionBulkFilter,
    active_sheet: Option<crate::state::SheetId>,
    design_management: &crate::state::DesignManagementCatalog,
    stimuli: &StimulusLibrary,
) {
    for component in &schematic.components {
        if matches!(component.kind, ComponentType::Ground | ComponentType::Port)
            || active_sheet.is_some_and(|sheet| {
                design_management.sheet_for_object_or_active(view_key, component.id) != Some(sheet)
            })
            || !component_matches_model_cell(component, &filter.model_cell)
            || !component_matches_current_property(
                &stimuli.driven(component),
                &filter.current_property,
            )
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
    let name = name.trim();
    // The fixed properties are known by either spelling; a parameter only by
    // its own, which may hold an underscore.
    match name.to_ascii_lowercase().replace(['_', '-'], " ").as_str() {
        "display" => Some(component.display_mode.label().to_owned()),
        "model" | "cell" => component
            .library_cell
            .as_ref()
            .map(|binding| binding.cell.clone())
            .or_else(|| Some(component.value.clone())),
        "value" => Some(component.value.clone()),
        "name" | "part" => Some(component.name.clone()),
        _ => parse_replacement_parameters_strict(&component.params)
            .ok()
            .and_then(|parameters| parameters.get(&name.to_ascii_lowercase()).cloned()),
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
