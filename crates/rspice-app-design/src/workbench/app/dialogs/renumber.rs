//! Design ▸ Renumber parts: new names in drawing order.
//!
//! The left of the dialog says what is numbered and in which order; the
//! right lists every part in reach with the name it would get, and a part
//! whose Keep box is ticked keeps its own. Each drawing is numbered on its
//! own, as Virtuoso names each cell view's instances on their own: a block's
//! `R1` and the `R1` of the drawing that places it are two parts. Renumber
//! gives the new names at once, with every probe, output and setup name that
//! follows a renamed part, as one undo step.

use std::collections::BTreeSet;

use egui::{Align, Context, Layout, Margin, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_ui_kit::widgets::table::{Cell, Column, DataTable, Group, RowKey, TableState};

use crate::state::{DesignManagementError, RenumberOrder, RenumberRequest, SchematicObjectKey};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::{
    CheckState, Dialog, DialogChoice, DialogHintTone, DialogSize, DialogTransactionTone, FormRows,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::RenumberExtent;
use crate::workbench::state::WorkbenchSession;

const TITLE: &str = "Renumber parts";
const PRIMARY: &str = "Renumber";
const SCOPES: [&str; 3] = [
    "This sheet",
    "This drawing",
    "Every drawing in the hierarchy",
];
const ORDERS: [&str; 2] = ["Across, then down", "Down, then across"];
/// The width of the column of choices beside the list.
const CHOICES_WIDTH: f32 = 220.0;
/// The tallest the body grows; past it the list scrolls.
const BODY_HEIGHT: f32 = 380.0;

/// What Renumber parts holds while it is open.
#[derive(Debug, Clone, Default)]
pub struct RenumberDialogState {
    pub open: bool,
    /// Which of [`SCOPES`] is chosen.
    scope: usize,
    /// Which of [`ORDERS`] is chosen.
    order: usize,
    /// The parts whose Keep box is ticked.
    keep: BTreeSet<SchematicObjectKey>,
    table: TableState,
    /// The list as last worked out; `None` until it is worked out again.
    plan: Option<RenumberPlan>,
    /// Why the last Renumber was refused.
    refusal: Option<String>,
}

impl RenumberDialogState {
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Choose the scope: the sheet in front (0), the drawing in front (1)
    /// or every drawing of its hierarchy (2).
    pub fn choose_scope(&mut self, scope: usize) {
        self.scope = scope.min(SCOPES.len() - 1);
        self.plan = None;
    }

    /// Choose the order: across, then down (0), or down, then across (1).
    pub fn choose_order(&mut self, order: usize) {
        self.order = order.min(ORDERS.len() - 1);
        self.plan = None;
    }

    /// Tick or clear the Keep box of `object`.
    pub fn keep_part(&mut self, object: &SchematicObjectKey, kept: bool) {
        if kept {
            self.keep.insert(object.clone());
        } else {
            self.keep.remove(object);
        }
        self.plan = None;
    }

    /// The list as it stands, worked out from `model` when anything it
    /// depends on has changed.
    pub fn plan(&mut self, model: &Model) -> &RenumberPlan {
        self.plan.get_or_insert_with(|| {
            RenumberPlan::work_out(model, self.scope, self.order, &self.keep)
        })
    }

    fn extent(scope: usize) -> RenumberExtent {
        match scope {
            0 => RenumberExtent::Sheet,
            1 => RenumberExtent::Drawing,
            _ => RenumberExtent::Hierarchy,
        }
    }

    fn renumber_order(order: usize) -> RenumberOrder {
        if order == 0 {
            RenumberOrder::AcrossThenDown
        } else {
            RenumberOrder::DownThenAcross
        }
    }
}

/// One part in reach, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenumberRow {
    pub object: SchematicObjectKey,
    pub name: String,
    /// The name Renumber gives it: its own when it keeps it.
    pub new_name: String,
    pub sheet: String,
    pub keep: bool,
}

/// What Renumber would do, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenumberOutcome {
    /// This many parts get new names.
    Renames(usize),
    /// Every name in reach is the one it would get.
    InOrder,
    /// Every part in reach keeps its name.
    AllKept,
    /// Nothing in reach has a name to give.
    NoParts,
    /// The list could not be worked out.
    Refused(String),
}

/// The list Renumber parts shows, worked out from the drawings.
#[derive(Debug, Clone)]
pub struct RenumberPlan {
    pub request: Option<RenumberRequest>,
    pub rows: Vec<RenumberRow>,
    /// Each drawing's label and its first row, when the list holds more than
    /// one drawing.
    pub groups: Vec<(String, usize)>,
    pub outcome: RenumberOutcome,
}

impl RenumberPlan {
    pub fn work_out(
        model: &Model,
        scope: usize,
        order: usize,
        keep: &BTreeSet<SchematicObjectKey>,
    ) -> Self {
        let request = match model.renumber_request(
            RenumberDialogState::extent(scope),
            RenumberDialogState::renumber_order(order),
            keep,
        ) {
            Ok(request) => request,
            Err(refusal) => return Self::refused(refusal),
        };
        let preview = model
            .workspace
            .content
            .design_management
            .annotation()
            .preview_renumbering(&request);
        let mappings = match &preview {
            Ok(preview) => Some(&preview.mappings),
            Err(
                DesignManagementError::NoChanges(_) | DesignManagementError::EmptyRenumberScope,
            ) => None,
            Err(error) => return Self::refused(error.to_string()),
        };
        let catalog = &model.workspace.content.design_management;
        // The drawing in front leads the list; the others follow in the
        // order they are numbered.
        let active = model.workspace.content.active_schematic_reference().key();
        let mut sequence = request.sequence();
        sequence.sort_by_key(|object| !object.object.cell_view_key().eq_ignore_ascii_case(&active));
        let mut rows = Vec::with_capacity(sequence.len());
        let mut groups = Vec::new();
        for object in &sequence {
            let drawing = object.object.cell_view_key();
            if groups
                .last()
                .is_none_or(|(key, _): &(String, usize)| key != drawing)
            {
                groups.push((drawing.to_owned(), rows.len()));
            }
            let new_name = mappings
                .and_then(|mappings| mappings.get(&object.object))
                .map_or_else(
                    || object.current_reference.clone(),
                    |mapping| mapping.new_reference.clone(),
                );
            let sheet = object
                .sheet_id
                .and_then(|id| catalog.sheet_catalog(drawing)?.find(id))
                .map_or_else(String::new, |sheet| sheet.name().to_owned());
            rows.push(RenumberRow {
                object: object.object.clone(),
                name: object.current_reference.clone(),
                new_name,
                sheet,
                keep: object.keep,
            });
        }
        let renames = mappings.map_or(0, |mappings| mappings.len());
        let outcome = if rows.is_empty() {
            RenumberOutcome::NoParts
        } else if renames > 0 {
            RenumberOutcome::Renames(renames)
        } else if rows.iter().all(|row| row.keep) {
            RenumberOutcome::AllKept
        } else {
            RenumberOutcome::InOrder
        };
        let groups = if groups.len() > 1 {
            groups
                .into_iter()
                .map(|(key, start)| (drawing_label(&key), start))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            request: Some(request),
            rows,
            groups,
            outcome,
        }
    }

    fn refused(refusal: String) -> Self {
        Self {
            request: None,
            rows: Vec::new(),
            groups: Vec::new(),
            outcome: RenumberOutcome::Refused(refusal),
        }
    }

    /// The line beside the buttons: what Renumber would do, or why it
    /// would do nothing.
    pub fn hint(&self) -> (String, DialogHintTone) {
        match &self.outcome {
            RenumberOutcome::Renames(1) => (
                "1 part gets a new name.".to_owned(),
                DialogHintTone::Neutral,
            ),
            RenumberOutcome::Renames(count) => (
                format!("{count} parts get new names."),
                DialogHintTone::Neutral,
            ),
            RenumberOutcome::InOrder => (
                "The names already run in order.".to_owned(),
                DialogHintTone::Neutral,
            ),
            RenumberOutcome::AllKept => (
                "Every part keeps its name.".to_owned(),
                DialogHintTone::Neutral,
            ),
            RenumberOutcome::NoParts => (
                "There are no named parts here to renumber.".to_owned(),
                DialogHintTone::Neutral,
            ),
            RenumberOutcome::Refused(refusal) => (refusal.clone(), DialogHintTone::Error),
        }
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

/// Whether Renumber parts can open: an editable schematic in front of an
/// open project.
pub fn renumber_available(model: &Model) -> bool {
    model.project_open.is_open() && !model.schematic_edit_read_only()
}

/// Open Renumber parts on the sheet in front, numbering across then down.
pub fn open_renumber_dialog(state: &mut RenumberDialogState) {
    *state = RenumberDialogState {
        open: true,
        ..RenumberDialogState::default()
    };
}

/// Give the parts their new names as the list shows them, and close.
/// Returns why nothing was renamed, if it was refused.
pub fn apply_renumbering(
    state: &mut RenumberDialogState,
    model: &mut Model,
) -> Result<usize, String> {
    let request = state
        .plan(model)
        .request
        .clone()
        .ok_or_else(|| "There is nothing to renumber.".to_owned())?;
    let renamed = model.renumber_parts(&request)?;
    state.close();
    Ok(renamed)
}

pub(in crate::workbench) fn render_renumber_dialog(
    state: &mut RenumberDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !state.open {
        return;
    }
    let writable = renumber_available(model);
    let plan = state.plan(model).clone();
    let (hint, tone) = plan.hint();
    let renames = matches!(plan.outcome, RenumberOutcome::Renames(_));
    let mut dialog = Dialog::new(TITLE, PRIMARY)
        .description(
            "Parts take new names in the order they lie on each sheet. Each drawing is              numbered on its own.",
        )
        .size(DialogSize::Manager)
        .flush_body()
        .overlay_scrollbar()
        .ghost("Cancel")
        .primary_enabled(writable && renames)
        .hint(hint)
        .hint_tone(tone);
    if let Some(refusal) = state.refusal.as_deref() {
        dialog = dialog.transaction_state(
            DialogTransactionTone::Error,
            "The parts were not renumbered",
            refusal,
        );
    }
    let mut choices_changed = false;
    let mut flipped = None;
    let mut all = None;
    let (scope, order, table) = (&mut state.scope, &mut state.order, &mut state.table);
    let choice = dialog.show(ctx, |ui| {
        // The choices on the left and the list on the right, each in a
        // rect of its own: the body is as tall as the taller of the two.
        let top = ui.cursor().min;
        let width = ui.available_width();
        let mut left = ui.new_child(
            UiBuilder::new()
                .max_rect(Rect::from_min_size(top, vec2(CHOICES_WIDTH, BODY_HEIGHT)))
                .layout(Layout::top_down(Align::Min)),
        );
        choices_changed = choices_column(&mut left, scope, order);
        let rule_x = top.x + CHOICES_WIDTH;
        let mut right = ui.new_child(
            UiBuilder::new()
                .max_rect(Rect::from_min_size(
                    pos2(rule_x + 1.0, top.y),
                    vec2((width - CHOICES_WIDTH - 1.0).max(0.0), BODY_HEIGHT),
                ))
                .layout(Layout::top_down(Align::Min)),
        );
        (flipped, all) = parts_table(&mut right, table, &plan);
        let height = left.min_rect().height().max(right.min_rect().height());
        ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let t = Tokens::get(ui.ctx());
        ui.painter().vline(
            rule_x,
            top.y..=top.y + height,
            Stroke::new(1.0, t.color.border),
        );
    });
    if let Some((row, keep)) = flipped
        && let Some(row) = plan.rows.get(row)
    {
        state.keep_part(&row.object, keep);
    }
    if let Some(keep) = all {
        for row in &plan.rows {
            state.keep_part(&row.object, keep);
        }
    }
    if choices_changed {
        state.plan = None;
    }
    match choice {
        DialogChoice::Primary if writable && renames => match apply_renumbering(state, model) {
            Ok(renamed) => workbench.prompt(if renamed == 1 {
                "Renumbered 1 part.".to_owned()
            } else {
                format!("Renumbered {renamed} parts.")
            }),
            Err(refusal) => {
                state.refusal = Some(refusal);
                state.plan = None;
            }
        },
        DialogChoice::Ghost | DialogChoice::Cancelled => state.close(),
        DialogChoice::Primary | DialogChoice::Secondary | DialogChoice::None => {}
    }
}

/// The scope and the order. Whether either changed.
fn choices_column(ui: &mut Ui, scope: &mut usize, order: &mut usize) -> bool {
    let mut changed = false;
    egui::Frame::new()
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(CHOICES_WIDTH - 24.0);
            let mut rows = FormRows::in_ui(ui);
            changed |= rows.choice("Scope", &SCOPES, scope);
            changed |= rows.choice("Order", &ORDERS, order);
        });
    changed
}

/// Every part in reach, its new name and its Keep box. The row whose box
/// was flipped, and how the head's box set every row, if it was pressed.
fn parts_table(
    ui: &mut Ui,
    state: &mut TableState,
    plan: &RenumberPlan,
) -> (Option<(usize, bool)>, Option<bool>) {
    let kept = plan.rows.iter().filter(|row| row.keep).count();
    let columns = [
        Column::words("Keep", 72.0)
            .checks(CheckState::of(kept, plan.rows.len()))
            .unsortable(),
        Column::name("Name", 90.0).unsortable(),
        Column::name("New name", 90.0).unsortable(),
        Column::name("Sheet", 120.0).unsortable(),
    ];
    let keys = plan
        .rows
        .iter()
        .map(|row| RowKey::Text(row.object.to_string()))
        .collect::<Vec<_>>();
    let groups = plan
        .groups
        .iter()
        .map(|(label, start)| Group::new(label.clone(), *start))
        .collect::<Vec<_>>();
    let max_height = ui.available_height().min(BODY_HEIGHT);
    let response = DataTable::new("design.renumber-parts", &columns, plan.rows.len())
        .state(state)
        .keys(&keys)
        .groups(&groups)
        .max_height(max_height)
        .show(ui, |index| {
            let row = &plan.rows[index];
            let new_name = if row.new_name == row.name {
                Cell::faint(&row.new_name)
            } else {
                Cell::text(&row.new_name)
            };
            vec![
                Cell::text("").check(row.keep),
                Cell::text(&row.name),
                new_name,
                Cell::text(&row.sheet),
            ]
        });
    (response.checked, response.checked_all.map(|(_, keep)| keep))
}
