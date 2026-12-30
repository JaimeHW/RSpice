//! The sheet rows of the design tree.
//!
//! A drawing of one sheet is the drawing itself, so sheets are rows only for
//! a drawing of several, in page order under the cell they are drawn for.
//! Each is a sheet's page number and name. A click shows the sheet and lists
//! it alone. On the drawing in front a drag reorders the pages, a
//! double-click or F2 renames the sheet where its name stands, and the row's
//! menu adds, renames, moves the selection to or deletes it.
//!
//! A row projects the drawing's sheet catalog and owns no copy of it. What
//! it asks of a sheet is raised as a [`SheetRequest`], which the sheets
//! feature carries out through the actions Design > Sheet runs, so a row and
//! a command never disagree about what a sheet is called or where it stands.
//! The rename and the drag are the only state held here, in egui memory, for
//! as long as the gesture lasts.

use egui::{Context, Id, Key, Modifiers, Response, Sense, Ui};

use super::hierarchy_tree::LineRow;
use super::rows::{self, Lead, NAME_AFTER_ICON, Row};
use crate::state::{SheetCatalog, SheetId, ViewType};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::MenuRowReason as _;
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::docks::navigator::{
    SCHEMATIC_NAV_LABEL_SIZE, SCHEMATIC_NAV_META_SIZE, SCHEMATIC_NAV_ROW_HEIGHT, row_context_menu,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::SheetRequest;

/// Air at either end of the line that says why a name was refused.
const REFUSAL_INSET: f32 = 12.0;
/// The drop caret's thickness.
const CARET_HEIGHT: f32 = 2.0;
/// Why a read-only drawing's sheets take no change, as Design > Sheet says.
const READ_ONLY: &str = "The active schematic is read-only.";

/// One sheet as a row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetRow {
    pub id: SheetId,
    pub page: u32,
    pub name: String,
}

impl SheetRow {
    /// What the row says, and what a screen reader is told: the page number,
    /// then the name.
    pub fn announced(&self) -> String {
        format!("{} {}", self.page, self.name)
    }
}

/// The sheets of the drawing on the canvas, in page order, while it has more
/// than one. A symbol, a source view or a deck project's empty top cell has
/// none to list.
pub fn sheet_rows(model: &Model) -> Vec<SheetRow> {
    let drawing = matches!(
        model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) && !model.is_netlist_first_without_schematic();
    model
        .multi_sheet_catalog()
        .filter(|_| drawing)
        .map(rows_of)
        .unwrap_or_default()
}

/// The sheets of `catalog` in page order.
pub(super) fn rows_of(catalog: &SheetCatalog) -> Vec<SheetRow> {
    catalog
        .sheets()
        .iter()
        .enumerate()
        .map(|(index, sheet)| SheetRow {
            id: sheet.id(),
            page: catalog
                .page_number_and_count(sheet.id())
                .map_or(index as u32 + 1, |(page, _)| page),
            name: sheet.name().to_owned(),
        })
        .collect()
}

/// The sheet being renamed and the name typed for it so far.
#[derive(Clone, Default, PartialEq, Eq)]
struct RenameGesture {
    sheet: Option<SheetId>,
    draft: String,
    /// The name last refused, and why: said under the field while it still
    /// holds that name.
    refused: Option<(String, String)>,
    /// Whether the field takes the keyboard on its next pass: as it
    /// appears, and after Enter is refused. A name refused as the field
    /// was left keeps it and its reason without taking the keyboard back.
    claim: bool,
}

impl RenameGesture {
    /// Start renaming `row`, from its name.
    fn of(row: &SheetRow) -> Self {
        Self {
            sheet: Some(row.id),
            draft: row.name.clone(),
            refused: None,
            claim: true,
        }
    }

    /// Why the name in the field was refused, while it still holds it.
    fn refusal(&self) -> Option<&str> {
        self.refused
            .as_ref()
            .filter(|(name, _)| *name == self.draft)
            .map(|(_, reason)| reason.as_str())
    }
}

/// Why the drawing's sheet catalog would refuse `name` for `sheet`: a name
/// another sheet has, or one a sheet cannot be called. Tried on a copy, so
/// the field can keep the name and say why before anything is asked of the
/// sheets feature.
fn rename_refusal(model: &Model, sheet: SheetId, name: &str) -> Option<String> {
    use rspice_design_model::design_management::DesignManagementError;

    let mut catalog = model.active_sheet_catalog()?.clone();
    let revision = catalog.find(sheet)?.revision();
    let error = catalog
        .rename_sheet(sheet, revision, name.to_owned())
        .err()?;
    Some(match error {
        DesignManagementError::DuplicateName { name, .. } => {
            format!("Another sheet is already named \u{201c}{name}\u{201d}.")
        }
        other => crate::schematic::view::notice_sentence(&other.to_string()),
    })
}

/// The sheet being dragged, the sheet on the canvas when the drag began,
/// and the page the drop would put it at.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct DragGesture {
    sheet: Option<SheetId>,
    started_on: Option<SheetId>,
    target: Option<usize>,
}

fn rename_id() -> Id {
    Id::new("workbench.design.navigator.sheets.rename")
}

fn drag_id() -> Id {
    Id::new("workbench.design.navigator.sheets.drag")
}

/// What a row's menu asked for.
enum RowMenu {
    New,
    Rename,
    MoveSelection,
    Delete,
}

/// What a press on a sheet's row asks of the tree.
pub(super) enum SheetAsk {
    Fold,
    /// Show the sheet and list it alone.
    Show(SheetId),
}

/// The sheet rows of the drawing in front while one pass draws them: the
/// rename and the drag under way, and what the rows ask for.
pub(super) struct SheetGestures {
    rename: RenameGesture,
    drag: DragGesture,
    active: Option<SheetId>,
    editable: bool,
    order: Vec<SheetId>,
    /// Each row drawn: its page's place, and the room it and what is
    /// unfolded under it take.
    painted: Vec<(usize, egui::Rect)>,
    request: Option<SheetRequest>,
}

impl SheetGestures {
    pub fn begin(ctx: &Context, model: &Model) -> Self {
        let order = model
            .multi_sheet_catalog()
            .into_iter()
            .flat_map(|catalog| catalog.sheets())
            .map(|sheet| sheet.id())
            .collect::<Vec<_>>();
        let active = model.active_sheet_id();
        let editable = !model.drawing_in_front_read_only();
        let (mut rename, mut drag) = ctx.data(|data| {
            (
                data.get_temp::<RenameGesture>(rename_id())
                    .unwrap_or_default(),
                data.get_temp::<DragGesture>(drag_id()).unwrap_or_default(),
            )
        });
        // A sheet switch retires a drag under way: the order it was aiming
        // at belongs to a drawing the canvas has already left.
        if drag.sheet.is_some() && drag.started_on != active {
            drag = DragGesture::default();
        }
        if rename
            .sheet
            .is_some_and(|sheet| !editable || !order.contains(&sheet))
        {
            rename = RenameGesture::default();
        }
        Self {
            rename,
            drag,
            active,
            editable,
            order,
            painted: Vec::new(),
            request: None,
        }
    }

    /// Draw one sheet's row, with `below` rows unfolded under it. A sheet of
    /// a drawing that is not in front takes a press and nothing else.
    pub fn row(
        &mut self,
        ui: &mut Ui,
        cx: &mut Cx<'_, DesignFeature>,
        line: &LineRow<'_>,
        sheet: &SheetRow,
        below: usize,
    ) -> (Response, Option<SheetAsk>) {
        if line.in_front && self.rename.sheet == Some(sheet.id) {
            return (self.rename(ui, cx, line, sheet), None);
        }
        let announced = sheet.announced();
        let draggable = line.in_front && self.editable;
        let row = Row {
            spoken: &announced,
            sense: if draggable {
                Sense::click_and_drag()
            } else {
                Sense::click()
            },
            ..line.row(Lead::Page(sheet.page), &sheet.name)
        };
        let drawn = rows::draw(ui, row);
        let response = drawn.row;
        // The row pressed takes the keyboard, as a row of a file list does,
        // so F2 renames the sheet just shown and the arrows go on from it.
        if response.clicked() {
            response.request_focus();
        }
        let ask = if drawn.caret_pressed {
            Some(SheetAsk::Fold)
        } else {
            response.clicked().then_some(SheetAsk::Show(sheet.id))
        };
        if line.in_front {
            self.gestures(ui, cx, &response, sheet, below);
        }
        (response, ask)
    }

    fn gestures(
        &mut self,
        ui: &Ui,
        cx: &Cx<'_, DesignFeature>,
        response: &Response,
        sheet: &SheetRow,
        below: usize,
    ) {
        let Some(place) = self.order.iter().position(|id| *id == sheet.id) else {
            return;
        };
        let mut room = response.rect;
        room.max.y += below as f32 * SCHEMATIC_NAV_ROW_HEIGHT;
        self.painted.push((place, room));
        if response.drag_started() {
            self.drag = DragGesture {
                sheet: Some(sheet.id),
                started_on: self.active,
                target: Some(place),
            };
        }
        if response.drag_stopped() {
            if let (Some(moved), Some(target)) = (self.drag.sheet, self.drag.target)
                && self.drag.started_on == self.active
                && target != place
            {
                self.request = Some(SheetRequest::Move {
                    sheet: moved,
                    to_index: target,
                });
            }
            self.drag = DragGesture::default();
        }
        let keyed = response.has_focus()
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F2));
        if self.editable && (response.double_clicked() || keyed) {
            self.rename = RenameGesture::of(sheet);
        }

        // What a greyed row of a sheet's menu says on hover.
        let read_only = (!self.editable).then_some(READ_ONLY);
        let current = self.active == Some(sheet.id);
        match row_menu(response, cx.model, sheet.id, current, read_only) {
            Some(RowMenu::New) => self.request = Some(SheetRequest::NewAfter(sheet.id)),
            Some(RowMenu::Rename) => self.rename = RenameGesture::of(sheet),
            Some(RowMenu::MoveSelection) => {
                self.request = Some(SheetRequest::MoveSelectionTo(sheet.id));
            }
            Some(RowMenu::Delete) => self.request = Some(SheetRequest::Delete(sheet.id)),
            None => {}
        }
    }

    /// The row of the sheet being renamed, and what became of the name.
    fn rename(
        &mut self,
        ui: &mut Ui,
        cx: &Cx<'_, DesignFeature>,
        line: &LineRow<'_>,
        sheet: &SheetRow,
    ) -> Response {
        let rename = &mut self.rename;
        let refusal = rename.refusal().map(str::to_owned);
        let (field, outcome) = rename_row(
            ui,
            line,
            sheet,
            &mut rename.draft,
            refusal.as_deref(),
            rename.claim,
        );
        match outcome {
            // Claimed until the field holds the keyboard.
            RenameOutcome::Pending { focused } => rename.claim &= !focused,
            RenameOutcome::Commit { entered } => {
                let name = rename.draft.trim().to_owned();
                // A refused name stays in the field, with why under it.
                let refused = (!name.is_empty() && name != sheet.name)
                    .then(|| rename_refusal(cx.model, sheet.id, &name))
                    .flatten();
                if let Some(reason) = refused {
                    // Enter takes the keyboard back to change the name;
                    // leaving the field does not, but the pass after a
                    // refused Enter, where the field lets go of it, keeps
                    // the claim Enter made.
                    let again = rename.refusal().is_some();
                    rename.claim = entered || (again && rename.claim);
                    rename.refused = Some((rename.draft.clone(), reason));
                } else {
                    if !name.is_empty() && name != sheet.name {
                        self.request = Some(SheetRequest::Rename {
                            sheet: sheet.id,
                            name,
                        });
                    }
                    self.rename = RenameGesture::default();
                }
            }
            RenameOutcome::Cancel => self.rename = RenameGesture::default(),
        }
        field
    }

    /// Mark where a dragged sheet would land, keep the gestures for the next
    /// pass and raise what the rows asked for.
    pub fn finish(mut self, ui: &Ui, cx: &mut Cx<'_, DesignFeature>) {
        if let Some(sheet) = self.drag.sheet {
            self.drag.target = drop_target(ui, &self.painted).or(self.drag.target);
            let from = self.order.iter().position(|id| *id == sheet);
            if let (Some(from), Some(target)) = (from, self.drag.target)
                && from != target
                && let Some((_, rect)) = self.painted.iter().find(|(place, _)| *place == target)
            {
                // The sheet lands after the row it is dropped on when it
                // moves down the pages, and before it when it moves up.
                let y = if target > from {
                    rect.bottom()
                } else {
                    rect.top()
                };
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(rect.left(), y - CARET_HEIGHT * 0.5),
                        egui::pos2(rect.right(), y + CARET_HEIGHT * 0.5),
                    ),
                    0.0,
                    Tokens::get(ui.ctx()).color.accent,
                );
            }
        }
        ui.ctx().data_mut(|data| {
            data.insert_temp(rename_id(), self.rename);
            data.insert_temp(drag_id(), self.drag);
        });
        if let Some(request) = self.request {
            cx.wb.outbox.push(request);
        }
    }
}

/// The page the pointer is over while a row is dragged: the sheet it is on
/// or among whose blocks it is, or the first or the last above or below them
/// all.
fn drop_target(ui: &Ui, painted: &[(usize, egui::Rect)]) -> Option<usize> {
    let pointer = ui.input(|input| input.pointer.interact_pos())?;
    let (first, last) = (painted.first()?, painted.last()?);
    if pointer.y < first.1.top() {
        return Some(first.0);
    }
    if pointer.y >= last.1.bottom() {
        return Some(last.0);
    }
    painted
        .iter()
        .find(|(_, rect)| rect.y_range().contains(pointer.y))
        .map(|(index, _)| *index)
}

enum RenameOutcome {
    /// Still typing; whether the field holds the keyboard.
    Pending {
        focused: bool,
    },
    /// Enter, or leaving the field; `entered` when it was Enter.
    Commit {
        entered: bool,
    },
    Cancel,
}

/// The row of the sheet being renamed: its page number, and the name in a
/// field where the name stood, which takes the keyboard when `claim` says
/// so. A name refused for `refusal` rings the field and stands the reason
/// under the row, from the name's left.
fn rename_row(
    ui: &mut Ui,
    line: &LineRow<'_>,
    row: &SheetRow,
    draft: &mut String,
    refusal: Option<&str>,
    claim: bool,
) -> (Response, RenameOutcome) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        Sense::hover(),
    );
    let number_x = rect.left() + line.icon_x();
    let page = row.page.to_string();
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), page.as_str())
    });
    ui.painter().text(
        egui::pos2(number_x, rect.center().y),
        egui::Align2::CENTER_CENTER,
        &page,
        theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular),
        t.color.text_faint,
    );
    let field = egui::Rect::from_min_max(
        egui::pos2(number_x + NAME_AFTER_ICON - 4.0, rect.top() + 1.0),
        egui::pos2(rect.right() - 6.0, rect.bottom() - 1.0),
    );
    let response = ui.put(
        field,
        egui::TextEdit::singleline(draft)
            .id(rename_id().with(row.id))
            .font(theme::sans(SCHEMATIC_NAV_LABEL_SIZE, FontWeight::Regular)),
    );
    // Claimed as the field appears and after Enter was refused, until it is
    // drawn holding the keyboard: claiming it on every pass would hold the
    // keyboard in the field until Escape once a name is refused.
    let held = response.has_focus();
    if claim && !held && !response.lost_focus() {
        response.request_focus();
    }
    if let Some(reason) = refusal {
        ui.painter().rect_stroke(
            field,
            t.radius,
            egui::Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
        crate::ui::widgets::compact_field_refusal(
            ui,
            rect.left() + REFUSAL_INSET,
            REFUSAL_INSET,
            reason,
        );
    }
    let entered = ui.input(|input| input.key_pressed(Key::Enter));
    let outcome = if ui.input(|input| input.key_pressed(Key::Escape)) {
        RenameOutcome::Cancel
    } else if response.lost_focus() || (response.has_focus() && entered) {
        RenameOutcome::Commit { entered }
    } else {
        RenameOutcome::Pending { focused: held }
    };
    (response, outcome)
}

/// The row's menu: a sheet after it, its name, the selection moved onto
/// it, and its deletion, which says when it asks first.
///
/// A greyed row says why on hover: `read_only` while the drawing takes no
/// change, and why the selection cannot move on Move selection here. The
/// drawing is asked only while the menu is open.
fn row_menu(
    response: &Response,
    model: &Model,
    sheet: SheetId,
    current: bool,
    read_only: Option<&str>,
) -> Option<RowMenu> {
    let (popup, _) = row_context_menu(response);
    let mut chosen = None;
    let row = |ui: &mut Ui, label: &str, refusal: Option<&str>| {
        let response = ui.add_enabled(refusal.is_none(), egui::Button::new(label));
        match refusal {
            Some(reason) => response.menu_row_reason(reason).clicked(),
            None => response.clicked(),
        }
    };
    popup.show(|ui| {
        if row(ui, "New sheet", read_only) {
            chosen = Some(RowMenu::New);
            ui.close();
        }
        if row(ui, "Rename\u{2026}", read_only) {
            chosen = Some(RowMenu::Rename);
            ui.close();
        }
        // The selection is on the sheet on the canvas, so only another
        // sheet's row can take it.
        if !current {
            let refusal = read_only.or_else(|| model.sheet_move_refusal());
            if row(ui, "Move selection here", refusal) {
                chosen = Some(RowMenu::MoveSelection);
                ui.close();
            }
        }
        ui.separator();
        // A sheet that holds objects asks what becomes of them first.
        let holds_objects = model
            .active_sheet_catalog()
            .is_some_and(|catalog| catalog.objects_on_sheet(sheet).next().is_some());
        let delete = if holds_objects {
            "Delete\u{2026}"
        } else {
            "Delete"
        };
        if row(ui, delete, read_only) {
            chosen = Some(RowMenu::Delete);
            ui.close();
        }
    });
    chosen
}
