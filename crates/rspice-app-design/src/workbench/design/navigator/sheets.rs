//! The Sheets rail: the sheets of the drawing on the canvas, in page order.
//!
//! A drawing of one sheet is the drawing itself, so the rail is drawn only
//! for a drawing of several. Each row is a sheet's page number and name, the
//! sheet on the canvas marked as the navigator marks where the canvas
//! stands. A click shows the sheet, a drag reorders the pages, a
//! double-click or F2 renames the sheet where its name stands, and the
//! row's menu adds, renames, moves the selection to or deletes it.
//!
//! The rail projects the drawing's sheet catalog and owns no copy of it.
//! What a row asks of a sheet is raised as a [`SheetRequest`], which the
//! sheets feature carries out through the actions Design > Sheet runs, so a
//! row and a command never disagree about what a sheet is called or where it
//! stands. The rename and the drag are the only state held here, in egui
//! memory, for as long as the gesture lasts.

use egui::{Id, Key, Modifiers, Response, Sense, Ui};

use super::{DesignNavigatorSection, matches_query, navigator_section_header, normalized};
use crate::state::{SheetId, ViewType};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::MenuRowReason as _;
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::docks::navigator::rail;
use crate::workbench::docks::navigator::{
    SCHEMATIC_NAV_LABEL_SIZE, SCHEMATIC_NAV_META_SIZE, SCHEMATIC_NAV_ROW_HEIGHT, row_context_menu,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::SheetRequest;

/// Where a row's page number is centred, and where its name starts: the
/// navigator's icon slot and label column.
const NUMBER_CENTRE_X: f32 = 33.5;
const NAME_LEFT: f32 = 47.0;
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
    let Some(catalog) = model.multi_sheet_catalog().filter(|_| drawing) else {
        return Vec::new();
    };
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

/// The Sheets group, drawn beneath the occurrences for a drawing of several
/// sheets. Returns whether it was drawn: a filter that matches no sheet's
/// name hides it, as it hides every rail it empties.
pub fn sheets_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let ctx = ui.ctx().clone();
    let rows = sheet_rows(cx.model);
    if rows.is_empty() {
        ctx.data_mut(|data| {
            data.remove_temp::<RenameGesture>(rename_id());
            data.remove_temp::<DragGesture>(drag_id());
        });
        return false;
    }
    let query = normalized(cx.wb.navigator_filter());
    let shown: Vec<(usize, &SheetRow)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| matches_query(&query, &[&row.name]))
        .collect();
    if shown.is_empty() {
        return false;
    }
    if !navigator_section_header(ui, DesignNavigatorSection::Sheets, &shown.len().to_string()) {
        return true;
    }

    let active = cx.model.active_sheet_id();
    let editable = !cx.model.drawing_in_front_read_only();
    // What a greyed row of a sheet's menu says on hover.
    let read_only = (!editable).then_some(READ_ONLY);
    let move_refusal = read_only.or_else(|| cx.model.sheet_move_refusal());
    // A filtered rail shows some of the pages, and a drop between two of
    // them says nothing about where the others go.
    let draggable = editable && query.is_empty();
    let mut rename = ctx
        .data(|data| data.get_temp::<RenameGesture>(rename_id()))
        .unwrap_or_default();
    let mut drag = ctx
        .data(|data| data.get_temp::<DragGesture>(drag_id()))
        .unwrap_or_default();
    // A sheet switch retires a drag under way: the order it was aiming at
    // belongs to a drawing the canvas has already left.
    if drag.sheet.is_some() && drag.started_on != active {
        drag = DragGesture::default();
    }
    if rename
        .sheet
        .is_some_and(|sheet| !editable || !rows.iter().any(|row| row.id == sheet))
    {
        rename = RenameGesture::default();
    }

    let mut request = None;
    let mut painted = Vec::with_capacity(shown.len());
    for (index, row) in shown {
        let current = active == Some(row.id);
        if rename.sheet == Some(row.id) {
            let refusal = rename.refusal().map(str::to_owned);
            match rename_row(ui, row, &mut rename.draft, refusal.as_deref(), rename.claim) {
                // Claimed until the field holds the keyboard.
                RenameOutcome::Pending { focused } => rename.claim &= !focused,
                RenameOutcome::Commit { entered } => {
                    let name = rename.draft.trim().to_owned();
                    // A refused name stays in the field, with why under it.
                    let refused = (!name.is_empty() && name != row.name)
                        .then(|| rename_refusal(cx.model, row.id, &name))
                        .flatten();
                    if let Some(reason) = refused {
                        // Enter takes the keyboard back to change the name;
                        // leaving the field does not, but the pass after a
                        // refused Enter, where the field lets go of it,
                        // keeps the claim Enter made.
                        let again = rename.refusal().is_some();
                        rename.claim = entered || (again && rename.claim);
                        rename.refused = Some((rename.draft.clone(), reason));
                    } else {
                        if !name.is_empty() && name != row.name {
                            request = Some(SheetRequest::Rename {
                                sheet: row.id,
                                name,
                            });
                        }
                        rename = RenameGesture::default();
                    }
                }
                RenameOutcome::Cancel => rename = RenameGesture::default(),
            }
            continue;
        }
        let response = sheet_row(ui, row, current, draggable);
        painted.push((index, response.rect));
        // The row pressed takes the keyboard, as a row of a file list does,
        // so F2 renames the sheet just shown and the arrows go on from it.
        if response.clicked() {
            response.request_focus();
        }

        if response.drag_started() {
            drag = DragGesture {
                sheet: Some(row.id),
                started_on: active,
                target: Some(index),
            };
        }
        if response.drag_stopped() {
            if let (Some(sheet), Some(target)) = (drag.sheet, drag.target)
                && drag.started_on == active
                && target != index
            {
                request = Some(SheetRequest::Move {
                    sheet,
                    to_index: target,
                });
            }
            drag = DragGesture::default();
        } else if response.double_clicked() && editable {
            rename = RenameGesture::of(row);
        } else if response.clicked() && !current {
            request = Some(SheetRequest::Open(row.id));
        }
        if editable
            && response.has_focus()
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F2))
        {
            rename = RenameGesture::of(row);
        }

        let objects = cx
            .model
            .active_sheet_catalog()
            .map_or(0, |catalog| catalog.objects_on_sheet(row.id).count());
        match row_menu(&response, current, read_only, move_refusal, objects) {
            Some(RowMenu::New) => request = Some(SheetRequest::NewAfter(row.id)),
            Some(RowMenu::Rename) => rename = RenameGesture::of(row),
            Some(RowMenu::MoveSelection) => request = Some(SheetRequest::MoveSelectionTo(row.id)),
            Some(RowMenu::Delete) => request = Some(SheetRequest::Delete(row.id)),
            None => {}
        }
    }

    if let Some(sheet) = drag.sheet {
        drag.target = drop_target(ui, &painted).or(drag.target);
        let from = rows.iter().position(|row| row.id == sheet);
        if let (Some(from), Some(target)) = (from, drag.target)
            && from != target
            && let Some((_, rect)) = painted.iter().find(|(index, _)| *index == target)
        {
            // The sheet lands after the row it is dropped on when it moves
            // down the pages, and before it when it moves up.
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

    ctx.data_mut(|data| {
        data.insert_temp(rename_id(), rename);
        data.insert_temp(drag_id(), drag);
    });
    if let Some(request) = request {
        cx.wb.outbox.push(request);
    }
    true
}

/// The page the pointer is over while a row is dragged: the row it is on,
/// or the first or the last above or below them all.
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

/// Paint one sheet's row: its page number in the icon slot, its name in the
/// label column, bright and heavier for the sheet on the canvas.
fn sheet_row(ui: &mut Ui, row: &SheetRow, current: bool, draggable: bool) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        Sense::hover(),
    );
    let mut sense = Sense::click();
    if draggable {
        sense |= Sense::DRAG;
    }
    let response = ui.interact(rect, Id::new(("navigator-sheet-row", row.id)), sense);
    let announced = row.announced();
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            current,
            announced.clone(),
        )
    });
    if response.hovered() || response.dragged() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    ui.painter().text(
        egui::pos2(rect.left() + NUMBER_CENTRE_X, rect.center().y),
        egui::Align2::CENTER_CENTER,
        row.page.to_string(),
        theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular),
        t.color.text_faint,
    );
    let name_left = rect.left() + NAME_LEFT;
    ui.painter()
        .with_clip_rect(egui::Rect::from_x_y_ranges(
            name_left..=(rect.right() - 8.0).max(name_left),
            rect.y_range(),
        ))
        .text(
            egui::pos2(name_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            &row.name,
            theme::sans(
                SCHEMATIC_NAV_LABEL_SIZE,
                if current {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Regular
                },
            ),
            if current {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
    theme::paint_focus_ring(ui, &response, rect);
    // One deeper than the band, as every rail's own rows are.
    rail::row(ui, &response, 1, None);
    response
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
    row: &SheetRow,
    draft: &mut String,
    refusal: Option<&str>,
    claim: bool,
) -> RenameOutcome {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        Sense::hover(),
    );
    let page = row.page.to_string();
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), page.as_str())
    });
    ui.painter().text(
        egui::pos2(rect.left() + NUMBER_CENTRE_X, rect.center().y),
        egui::Align2::CENTER_CENTER,
        &page,
        theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular),
        t.color.text_faint,
    );
    let field = egui::Rect::from_min_max(
        egui::pos2(rect.left() + NAME_LEFT - 4.0, rect.top() + 1.0),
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
    if ui.input(|input| input.key_pressed(Key::Escape)) {
        RenameOutcome::Cancel
    } else if response.lost_focus() || (response.has_focus() && entered) {
        RenameOutcome::Commit { entered }
    } else {
        RenameOutcome::Pending { focused: held }
    }
}

/// The row's menu: a sheet after it, its name, the selection moved onto
/// it, and its deletion, which says when it asks first.
///
/// A greyed row says why on hover: `read_only` while the drawing takes no
/// change, and `move_refusal` on Move selection here while the selection
/// cannot move.
fn row_menu(
    response: &Response,
    current: bool,
    read_only: Option<&str>,
    move_refusal: Option<&str>,
    objects: usize,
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
        if !current && row(ui, "Move selection here", move_refusal) {
            chosen = Some(RowMenu::MoveSelection);
            ui.close();
        }
        ui.separator();
        // A sheet that holds objects asks what becomes of them first.
        let delete = if objects > 0 {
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
