//! The Problems page: the conditions that currently stand against the design.
//!
//! A problem is a condition, not an event. That is the whole difference
//! between this page and the Console beside it: the Console records what
//! happened in the session, in the order it happened, and keeps it after it
//! stops being true; this page states what is wrong with the design right
//! now, and a finding leaves it when the design stops earning it.
//!
//! Everything here follows from that. A finding is reported once, by whatever
//! owns the condition, and never copied into the log as well — the page does
//! not read the log at all, which is what stopped it from being a severity
//! filter over the session's history. A finding whose inputs have since
//! changed is shown faint and said to be stale rather than quietly dropped,
//! because "no findings" and "nobody has looked" are different answers and a
//! tool that confuses them is lying. A finding that knows where it is, is a
//! target: clicking it goes there.
//!
//! The page is one dense table with a toolbar over it, and the table takes
//! the rest of the page. Columns are sized to their content, measured in the
//! font they are printed in; they used to be fixed at 58 px and 62 px — eight
//! characters — which was enough for the Console's `DRC` source tag and
//! nowhere near enough for `Component M1`. One row is one line: the message is
//! elided in the table and stated in full in the row's tooltip, which is also
//! what lets the body scroll by a row height that is actually a row's height.
//! What can be done with a finding is on its row too, in its right-click menu,
//! as in every problem list this page is measured against.
//!
//! The current row is not the page's own: it is the one current finding, held
//! by canonical identity in the store, and the canvas finding tour stands on
//! exactly the same one.
//!
//! The table is one stop in the keyboard's Tab order, not one per row. Inside
//! it the arrows, Home, End and the page keys move over the findings and the
//! group headers between them, as in a tree: Left goes from a finding to its
//! header and closes an open one, Right opens a closed header and goes into an
//! open one, and Enter or Space opens or closes the header stood on. Enter
//! follows a finding and Escape lets it go; Tab leaves. Command-C copies the
//! finding stood on, and Shift+F10 or the Menu key opens its menu. Following a
//! finding — by Enter or by a click — lets go of the keyboard, and a finding
//! followed to the drawing gives it to the canvas, so the canvas's own keys
//! act on what the finding named without a second click to reach it.

pub mod arrange;
pub mod grid;
mod row_actions;
mod strip;

use std::borrow::Cow;

use egui::{Key, Modifiers, Ui};
use rspice_ui_kit::arranged::Noted as _;

use super::{
    CONSOLE_BODY_PADDING_TOP, CONSOLE_BODY_PADDING_X, CONSOLE_FONT_SIZE, CONSOLE_ROW_MIN_HEIGHT,
    muted, padded, prose_fits, toolbar,
};
use crate::diagnostics::LogAnchor;
use crate::ui::theme::{self, FontWeight};
use crate::workbench::app_state::diagnostic_store::listing::{
    DiagnosticListing, DiagnosticRow, EmptyReason, ListingSource, RowStanding, listing_in_pass,
};
use crate::workbench::app_state::diagnostic_store::{
    DiagnosticLevel, DiagnosticRoute, OverflowStep,
};
use crate::workbench::app_state::session::shortcuts::{
    report_escape_owner, request_engineering_canvas_focus,
};
use crate::workbench::app_state::waivers::{WaiverAction, WaiverTarget};
use crate::workbench::framework::workbench_host::ConsoleHost;
use crate::workbench::state::problems_view::{ProblemColumn, ProblemsView, WaiverDraft};

use crate::ui::widgets::{Problem, StatusMark};
use arrange::{Arrangement, Line};
use grid::{Columns, RowMark};

/// The counts the tab strip shows and the status bar states, under one rule:
/// an error is a condition that stops the design working, a warning is a
/// current finding at the warning level, a note is every other current
/// finding, and a stale finding is none of these — it is a finding about a
/// design that no longer exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProblemCount {
    pub errors: usize,
    pub warnings: usize,
    pub notes: usize,
}

impl ProblemCount {
    pub const fn total(self) -> usize {
        self.errors + self.warnings + self.notes
    }

    /// The counts in words, for the tab's accessible name and its tooltip,
    /// as the status bar says them. The badge itself has room for one
    /// number; this is where the number is broken down, so the strip never
    /// implies that twelve warnings are twelve errors.
    pub fn announcement(self) -> String {
        crate::ui::accessibility::finding_counts_and_info(self.errors, self.warnings, self.notes)
    }
}

/// The counts behind the tab strip's badge. Derived from exactly the rows the
/// page lists, read once for the pass the page reads them in, so the badge can
/// never disagree with the body under it.
pub fn active_problem_count(state: &impl ListingSource, pass: u64) -> ProblemCount {
    let counts = listing_in_pass(state, pass).counts();
    ProblemCount {
        errors: counts.errors,
        warnings: counts.warnings,
        notes: counts.notes(),
    }
}

/// What one frame of the page asks the session to change.
///
/// The page holds the list it is drawing, which borrows the session; the
/// session cannot be moved while that borrow stands. Collecting the frame's
/// intent and applying it afterwards is what keeps a page from being a place
/// where anything can happen.
#[derive(Default)]
struct PageIntent {
    route: Option<DiagnosticRoute>,
    /// A finding whose producer-offered edits the reader asked to apply.
    fix: Option<uuid::Uuid>,
    clipboard: Option<String>,
    /// A waiver the reader asked to record, or to take away.
    waiver: Option<WaiverEdit>,
    /// A finding the reader asked to take off the list.
    dismiss: Option<uuid::Uuid>,
}

/// A change to a waiver stored with a cellview, as the page asks for it.
enum WaiverEdit {
    Record {
        target: WaiverTarget,
        reason: String,
    },
    Remove(WaiverTarget),
}

/// The current row, as this frame is reading and editing it.
///
/// `finding` is the one piece of state the canvas tour shares; `listed` is
/// this frame's projection of it onto the rows the page is printing.
struct Selection {
    /// Which listed row it is, when the filters are listing it at all.
    listed: Option<usize>,
    finding: Option<uuid::Uuid>,
}

impl Selection {
    fn clear(&mut self) {
        self.listed = None;
        self.finding = None;
    }
}

/// What the body was when it was last drawn: the finding or group header it
/// stood on, the height it was given and where it was scrolled to.
///
/// The body brings the current line into view when it moved under it — by a
/// key, by a click or by the canvas tour — and when height the body lost to
/// a smaller dock took the current line out of view. It leaves the reader's
/// own scrolling alone otherwise.
#[derive(Debug, Clone, Copy, Default)]
struct BodyMemory {
    finding: Option<uuid::Uuid>,
    /// The header stood on, by its identity.
    group: Option<egui::Id>,
    height: f32,
    offset: f32,
}

impl BodyMemory {
    fn id() -> egui::Id {
        egui::Id::new("workbench.problems.body")
    }

    fn load(ctx: &egui::Context) -> Self {
        ctx.data(|data| data.get_temp(Self::id()))
            .unwrap_or_default()
    }

    fn store(self, ctx: &egui::Context) {
        ctx.data_mut(|data| data.insert_temp(Self::id(), self));
    }
}

/// Draw the page. Returns whether the reader recorded or took away a waiver:
/// that changes what refuses a run, so the caller drops whatever run was
/// prepared or checked under the waivers as they stood.
pub fn problems(ui: &mut Ui, state: &mut impl ConsoleHost) -> bool {
    let mut view = state.workbench().problems_view.clone();
    let mut selection = Selection {
        listed: None,
        finding: state.model().diagnostics.current_finding(),
    };
    let mut intent = PageIntent::default();
    {
        let listed = listing_in_pass(state, ui.ctx().cumulative_pass_nr());
        let total = listed.len();
        let (arrangement, current) = arrange::arrange(ui.ctx(), &listed, &view, selection.finding);
        toolbar(ui, |ui| {
            strip::filter_strip(ui, &mut view, &arrangement.tally);
            if total > 0 && view.is_filtered() && strip::filtered_out(ui, arrangement.listed, total)
            {
                view.clear_filters();
            }
        });
        if total == 0 {
            // Nothing to list is not a table with no rows: it is one claim,
            // under the toolbar the first finding will find there.
            ui.add_space(CONSOLE_BODY_PADDING_TOP);
            if prose_fits(ui) {
                padded(ui, |ui| muted(ui, &empty_state(listed.empty_reason())));
            }
            drop(listed);
            state.workbench_mut().problems_view = view;
            return false;
        }
        let columns = Columns::measure(
            ui,
            &arrangement.tally.widest,
            ui.available_rect_before_wrap().x_range(),
        );
        let note = note(&listed);
        let note_height = note.as_deref().map_or(0.0, |note| note_height(ui, note));
        // The header, the rows and the note under them show only where the
        // header, one whole row and the note fit under the toolbar. A dock
        // dragged shorter shows the toolbar alone, rather than a header band
        // or a row cut by its bottom edge.
        let shows_table = ui.available_height() + 0.5
            >= grid::HEADER_HEIGHT + CONSOLE_ROW_MIN_HEIGHT + note_height;
        if shows_table && let Some(column) = grid::header(ui, &columns, &view) {
            view.order_by(column);
        }

        selection.listed = current;
        // A header is stood on only while no finding is current, so a finding
        // made current anywhere — the canvas tour included — takes the
        // keyboard off it; and a header no longer printed is stood on by
        // nobody.
        if selection.finding.is_some()
            || view
                .current_group
                .as_deref()
                .is_some_and(|label| arrangement.group_named(label).is_none())
        {
            view.current_group = None;
        }
        let body = BodyMemory::load(ui.ctx());
        let raise_menu = keyboard(
            ui,
            &listed,
            &arrangement,
            state,
            &body,
            &mut view,
            &mut selection,
            &mut intent,
        );
        // Everything under the header, down to the dock's foot, is the
        // table's: its last row cut by the foot as a scrolled list's is.
        let height = if shows_table {
            (ui.available_height() - note_height).max(0.0)
        } else {
            0.0
        };
        table(
            ui,
            &Table {
                listed: &listed,
                arrangement: &arrangement,
                columns: &columns,
                height,
                raise_menu,
            },
            body,
            &mut view,
            &mut selection,
            &mut intent,
            state,
        );
        if shows_table && let Some(note) = note {
            padded(ui, |ui| muted(ui, &note));
        }
    }

    // A reason typed for one finding is never recorded against another: the
    // draft goes when the reader stands anywhere else.
    if view
        .waiving
        .as_ref()
        .is_some_and(|draft| selection.finding != Some(draft.finding))
    {
        view.waiving = None;
    }
    state.workbench_mut().problems_view = view;
    state
        .model_mut()
        .diagnostics
        .set_current_finding(selection.finding);
    if let Some(route) = intent.route {
        if lands_on_canvas(&route) {
            request_engineering_canvas_focus(ui.ctx());
        }
        state.model_mut().diagnostics.request_route(route);
    }
    if let Some(text) = intent.clipboard {
        ui.ctx().copy_text(text);
    }
    if let Some(finding) = intent.fix {
        // A fix that asks for a file says nothing when the picker is closed.
        // What is refused before the press greys the fix; what fails once it
        // is pressed, a file that does not read or text that moved, is
        // raised where the reader is looking.
        match state.apply_quick_fix(finding) {
            Ok(text) if text.is_empty() => {}
            Ok(text) => state.workbench_mut().prompt(text),
            Err(refused) => state.model_mut().report_failure("Fix not applied", refused),
        }
    }
    if let Some(finding) = intent.dismiss {
        state.model_mut().dismiss_import_row(finding);
    }
    intent
        .waiver
        .is_some_and(|edit| apply_waiver_edit(state, edit))
}

/// Record or take away a waiver, as an edit of the cellview that stores it.
/// Returns whether it was made.
///
/// A recorded waiver closes the reason it was written in. A refused one keeps
/// it, so what the reader typed is not lost to a refusal they can repair —
/// a read-only project made writable, a cellview opened.
fn apply_waiver_edit(state: &mut impl ConsoleHost, edit: WaiverEdit) -> bool {
    match edit {
        // The popup stays open with the reason typed, and says why there.
        WaiverEdit::Record { target, reason } => match state.waive_finding(&target, &reason) {
            Ok(()) => {
                state.workbench_mut().problems_view.waiving = None;
                true
            }
            Err(refused) => {
                if let Some(draft) = state.workbench_mut().problems_view.waiving.as_mut() {
                    draft.refusal = Some(refused);
                }
                false
            }
        },
        WaiverEdit::Remove(target) => match state.remove_finding_waiver(&target) {
            Ok(()) => true,
            Err(refused) => {
                state
                    .model_mut()
                    .report_failure("Waiver not removed", refused);
                false
            }
        },
    }
}

/// Everything the table needs to draw itself, so the row loop takes one
/// argument per concern rather than nine positional ones.
struct Table<'a, 'listing> {
    listed: &'a DiagnosticListing<'listing>,
    arrangement: &'a Arrangement,
    columns: &'a Columns,
    height: f32,
    /// Whether the keyboard asked for the current finding's menu this frame.
    raise_menu: bool,
}

/// How a pressed line left the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    /// A finding was followed into another surface.
    Followed,
    /// A finding with nowhere to go, or a group header: the reader stays in
    /// the table.
    Stayed,
}

fn table(
    ui: &mut Ui,
    table: &Table<'_, '_>,
    body: BodyMemory,
    view: &mut ProblemsView,
    selection: &mut Selection,
    intent: &mut PageIntent,
    state: &impl ConsoleHost,
) {
    // The pitch the body lays rows out at, which is the row height plus
    // whatever the enclosing dock spaces its rows by — the same arithmetic
    // `show_rows` does, read from the same place rather than assumed.
    let pitch = CONSOLE_ROW_MIN_HEIGHT + ui.spacing().item_spacing.y;
    // Never taller than it was given: egui otherwise keeps a scrolled area
    // at least 64 points tall, and a body that overran its room pushed the
    // note under it off the bottom of the dock.
    let mut area = egui::ScrollArea::vertical()
        .id_salt("workbench.problems")
        .auto_shrink([false, true])
        .max_height(table.height)
        .min_scrolled_height(0.0);
    let cursor = cursor_group(table.arrangement, selection, view);
    let header = view.current_group.as_deref().map(grid::group_id);
    let moved = body.finding != selection.finding || body.group != header;
    let shrank = table.height + 0.5 < body.height;
    if (moved || shrank)
        && let Some(line) = cursor_line(table.arrangement, selection, cursor)
        && (moved || shrink_hid(line, &body, table.height, pitch))
        && let Some(offset) = reveal_offset(line, body.offset, table.height, pitch)
    {
        area = area.vertical_scroll_offset(offset);
    }
    let mut press = None;
    // The line the keyboard stood on as the frame was drawn, and a line the
    // pointer pressed during it, which is where the keyboard stands after.
    let mut cursor_row = None;
    let mut pressed_row = None;
    let output = area.show_rows(
        ui,
        CONSOLE_ROW_MIN_HEIGHT,
        table.arrangement.lines(),
        |ui, range| {
            for line in range {
                match table.arrangement.line(line) {
                    Some(Line::Group(group)) => {
                        let Some(info) = table.arrangement.group(group) else {
                            continue;
                        };
                        let response =
                            grid::group_header(ui, table.columns, info, cursor == Some(group));
                        if response.clicked() {
                            // A header click opens or closes it and stands the
                            // keyboard on it, in the table.
                            view.collapse(&info.label, !info.collapsed);
                            selection.clear();
                            view.current_group = Some(info.label.clone());
                            press = Some(Press::Stayed);
                            pressed_row = Some((response.id, response.rect));
                        } else if cursor == Some(group) {
                            cursor_row = Some((response.id, response.rect));
                        }
                    }
                    Some(Line::Row(index)) => {
                        let Some((id, rect, pressed)) =
                            finding_row(ui, table, index, view, selection, intent, state)
                        else {
                            continue;
                        };
                        if pressed.is_some() {
                            press = pressed;
                            pressed_row = Some((id, rect));
                            view.current_group = None;
                        } else if cursor.is_none() && selection.listed == Some(index) {
                            cursor_row = Some((id, rect));
                        }
                    }
                    None => {}
                }
            }
        },
    );
    let output = output.noted(ui.ctx());

    // The table's one keyboard stop, laid over the rows it moves through.
    let response = grid::body(ui, output.inner_rect, pressed_row.or(cursor_row));
    match press {
        Some(Press::Followed) => response.surrender_focus(),
        Some(Press::Stayed) if !response.has_focus() => response.request_focus(),
        Some(Press::Stayed) | None => {}
    }
    // After the press, so the frame a click gave the table focus records it:
    // an Escape on the very next frame is still the table's, and so is Copy.
    report_escape_owner(&response);
    rspice_ui_kit::input::claim_command_keys(
        ui.ctx(),
        response.id,
        rspice_ui_kit::input::CommandKeys::Only(&[Key::C]),
    );
    BodyMemory {
        finding: selection.finding,
        group: view.current_group.as_deref().map(grid::group_id),
        height: table.height,
        offset: output.state.offset.y,
    }
    .store(ui.ctx());
}

/// The group header the keyboard stands on, by group index: the header stood
/// on, or the header of a closed group the current finding is in.
fn cursor_group(
    arrangement: &Arrangement,
    selection: &Selection,
    view: &ProblemsView,
) -> Option<usize> {
    match (selection.finding, selection.listed) {
        (None, _) => arrangement.group_named(view.current_group.as_deref()?),
        // Only a closed group can hide the finding, so the walk that finds a
        // finding's group is made only while one is closed.
        (Some(_), Some(index)) if arrangement.hides_collapsed_rows() => {
            arrangement.group_of(index).filter(|group| {
                arrangement
                    .group(*group)
                    .is_some_and(|group| group.collapsed)
            })
        }
        (Some(_), _) => None,
    }
}

/// The printed line the keyboard stands on: `group`'s header, where it stands
/// on one, or else the current finding's row.
fn cursor_line(
    arrangement: &Arrangement,
    selection: &Selection,
    group: Option<usize>,
) -> Option<usize> {
    match group {
        Some(group) => arrangement.header_line(group),
        None => selection
            .listed
            .and_then(|index| arrangement.line_of(index)),
    }
}

/// Stand the keyboard on printed line `line`. A finding's line makes it the
/// current finding; a header's makes it the header stood on, with no finding
/// current.
fn stand_on(
    line: usize,
    listed: &DiagnosticListing<'_>,
    arrangement: &Arrangement,
    view: &mut ProblemsView,
    selection: &mut Selection,
) {
    match arrangement.line(line) {
        Some(Line::Row(index)) => {
            selection.listed = Some(index);
            selection.finding = listed.facet(index).map(|facet| facet.id);
            view.current_group = None;
        }
        Some(Line::Group(group)) => {
            selection.clear();
            view.current_group = arrangement.group(group).map(|group| group.label.clone());
        }
        None => {}
    }
}

/// Whether the height the body lost since it was last drawn took line `line`
/// out of view: the line showed then, if only in part, and the body's new
/// bottom edge now cuts it.
///
/// A line the reader had scrolled away from is not brought back. Bringing it
/// back is what took the reader's place from them whenever the dock shrank.
fn shrink_hid(line: usize, body: &BodyMemory, height: f32, pitch: f32) -> bool {
    let top = line as f32 * pitch;
    let bottom = top + CONSOLE_ROW_MIN_HEIGHT;
    let showed = bottom > body.offset + 0.5 && top < body.offset + body.height - 0.5;
    showed && bottom - 0.5 > body.offset + height
}

/// One finding's row, with the click that follows it, the tooltip that states
/// it in full, the menu of what can be done with it, and the popup its waiver
/// asks for a reason in. Returns the row's identity and rectangle, and how a
/// press on it left the keyboard.
fn finding_row(
    ui: &mut Ui,
    table: &Table<'_, '_>,
    index: usize,
    view: &mut ProblemsView,
    selection: &mut Selection,
    intent: &mut PageIntent,
    state: &impl ConsoleHost,
) -> Option<(egui::Id, egui::Rect, Option<Press>)> {
    let row = table.listed.row(index)?;
    // Asked before the row is drawn: a finding whose object the drawing no
    // longer carries must not look like a jump.
    let refusal = row
        .route
        .as_ref()
        .and_then(|route| route_refusal(state, route));
    let route = row.route.clone().filter(|_| refusal.is_none());
    let id = grid::row_id(row.id);
    let response = grid::row(
        ui,
        table.columns,
        &grid::RowCells {
            mark: row_mark(&row),
            severity: &severity_cell(&row),
            code: row.code,
            subject: &row.subject,
            producer: &producer_name(row.producer),
            location: &row.location,
            message: row.message,
            current: row.current(),
            target: route.is_some(),
            selected: selection.finding == Some(row.id),
        },
        id,
    );
    let rect = response.rect;
    let mut press = None;
    if response.clicked() {
        selection.finding = Some(row.id);
        selection.listed = Some(index);
        press = Some(if route.is_some() {
            Press::Followed
        } else {
            Press::Stayed
        });
        intent.route = route;
    }
    if table.raise_menu && selection.finding == Some(row.id) {
        // A menu the keyboard raised has no pointer to open at: it opens under
        // the row's first column of text.
        crate::ui::widgets::raise_context_menu(
            &response,
            egui::pos2(rect.left() + CONSOLE_BODY_PADDING_X, rect.bottom()),
        );
    }
    // Greyed, saying why, where the document that stores the waiver cannot be
    // edited here: the edit would refuse for that reason.
    let waiver_refusal = row.waiver_action.and_then(|action| {
        state
            .model()
            .waiver_edit_refusal(&action.target().cell_view)
    });
    let listed = row_actions::Listed {
        count: table.arrangement.listed,
        collapsed: table.arrangement.hides_collapsed_rows(),
    };
    let mut choice = None;
    // A press on a greyed row says why rather than closing the menu, so the
    // menu closes on a choice or a press outside it.
    crate::ui::widgets::context_menu_popup(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            // Asked only while the menu is open, not for every row drawn.
            let fix_refusal = row
                .current()
                .then(|| state.quick_fix_refusal(row.id))
                .flatten();
            let refusals = row_actions::Refusals {
                waiver: waiver_refusal.as_deref(),
                fix: fix_refusal.as_deref(),
                route: &|route| route_refusal(state, route),
            };
            choice = row_actions::menu(ui, &row, listed, &refusals);
            if choice.is_some() {
                ui.close();
            }
        });
    match (choice, row.waiver_action) {
        (Some(row_actions::RowChoice::Go(route)), _) => intent.route = Some(route),
        (Some(row_actions::RowChoice::Fix), _) => intent.fix = Some(row.id),
        (Some(row_actions::RowChoice::Dismiss), _) => intent.dismiss = Some(row.id),
        (Some(row_actions::RowChoice::Copy), _) => intent.clipboard = Some(copy_of(&row)),
        (Some(row_actions::RowChoice::CopyListed), _) => {
            intent.clipboard = Some(copy_of_listed(table.listed, table.arrangement));
        }
        // The reason is asked for under the row, which has to be current for
        // the reason to be kept.
        (Some(row_actions::RowChoice::Waive), Some(WaiverAction::Waive(_))) => {
            selection.finding = Some(row.id);
            selection.listed = Some(index);
            view.current_group = None;
            view.waiving = Some(WaiverDraft::new(row.id));
        }
        (
            Some(row_actions::RowChoice::RemoveWaiver),
            Some(WaiverAction::Remove(target) | WaiverAction::Delete(target)),
        ) => intent.waiver = Some(WaiverEdit::Remove(target.clone())),
        _ => {}
    }
    if view
        .waiving
        .as_ref()
        .is_some_and(|draft| draft.finding == row.id)
    {
        waiver_reason(ui, &row, rect, view, intent);
    }
    // Spelled out only while it is shown, rather than for every row drawn,
    // and shown at the pointer: a row runs the width of the dock, and a
    // tooltip under its left end covered the columns the reader came from.
    response.on_hover_ui_at_pointer(|ui| {
        let printed = row_actions::Printed {
            code: table.columns.holds(ProblemColumn::Code, row.code),
            producer: table
                .columns
                .holds(ProblemColumn::Producer, &producer_name(row.producer)),
        };
        ui.label(row_actions::tooltip(&row, printed, refusal.as_deref()));
    });
    Some((id, rect, press))
}

/// The popup under `row`'s rectangle `rect` that asks for the reason to waive
/// it, while a waiver is being written for it.
fn waiver_reason(
    ui: &Ui,
    row: &DiagnosticRow<'_>,
    rect: egui::Rect,
    view: &mut ProblemsView,
    intent: &mut PageIntent,
) {
    // A finding can stop being waivable while its reason is being typed —
    // waived from elsewhere, or gone stale under a re-check — and the reason
    // then has nothing left to be recorded against.
    let Some(WaiverAction::Waive(target)) = row.waiver_action else {
        view.waiving = None;
        return;
    };
    let Some(draft) = view.waiving.as_mut() else {
        return;
    };
    match row_actions::waiver_popup(ui, rect, draft) {
        Some(row_actions::WaiverStep::Record) => {
            intent.waiver = Some(WaiverEdit::Record {
                target: target.clone(),
                reason: draft.reason.clone(),
            });
        }
        Some(row_actions::WaiverStep::Cancel) => view.waiving = None,
        None => {}
    }
}

/// Where the body has to scroll to for printed line `line` to be wholly in
/// view, or `None` when it already is. Measured in the body's own pixels, so a
/// row the edge cuts in half counts as out of view, and the move is the least
/// that brings it in.
fn reveal_offset(line: usize, offset: f32, height: f32, pitch: f32) -> Option<f32> {
    let top = line as f32 * pitch;
    let bottom = top + CONSOLE_ROW_MIN_HEIGHT;
    if top + 0.5 < offset {
        return Some(top);
    }
    if bottom - 0.5 > offset + height {
        return Some((bottom - height).max(0.0));
    }
    None
}

/// The keys the table takes while it holds focus.
#[derive(Debug, Default)]
struct Keys {
    down: bool,
    up: bool,
    left: bool,
    right: bool,
    home: bool,
    end: bool,
    page_down: bool,
    page_up: bool,
    enter: bool,
    escape: bool,
    /// Command-C, or the platform's copy, which arrives as its own event.
    copy: bool,
    /// Shift+F10 or the Menu key.
    menu: bool,
}

/// Move over the findings and group headers, open or close the header stood
/// on, follow a finding, copy it, or let go. Returns whether the keyboard
/// asked for the menu of the finding stood on.
///
/// The keys are taken only while the table holds focus, so the page never
/// swallows a key from the surface a reader is actually in. They are consumed
/// rather than read, so a table that handles Enter does not also hand it to
/// whatever is listening behind the dock.
fn keyboard(
    ui: &Ui,
    listed: &DiagnosticListing<'_>,
    arrangement: &Arrangement,
    state: &impl ConsoleHost,
    body: &BodyMemory,
    view: &mut ProblemsView,
    selection: &mut Selection,
    intent: &mut PageIntent,
) -> bool {
    let id = grid::body_id();
    let (focused, let_go) = ui.memory(|memory| {
        (
            memory.has_focus(id),
            memory.had_focus_last_frame(id) && memory.focused().is_none(),
        )
    });
    if !focused {
        // egui lets go of a focused widget on Escape at the start of the
        // frame, before any page runs, unless the widget's lock filter claims
        // it — and a filter is in force only from the second frame a widget
        // holds focus. The Escape that let go on that first frame was still
        // the reader's, and still lets go of the line stood on.
        if let_go && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            selection.clear();
            view.current_group = None;
        }
        return false;
    }
    let menu_key = rspice_ui_kit::input::menu_key_pressed(ui.ctx());
    let keys = ui.input_mut(|input| {
        let copied = input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::Copy));
        input
            .events
            .retain(|event| !matches!(event, egui::Event::Copy));
        let copy = input.consume_key(Modifiers::COMMAND, Key::C) || copied;
        let menu = input.consume_key(Modifiers::SHIFT, Key::F10) || menu_key;
        let mut take = |key| input.consume_key(Modifiers::NONE, key);
        Keys {
            down: take(Key::ArrowDown),
            up: take(Key::ArrowUp),
            left: take(Key::ArrowLeft),
            right: take(Key::ArrowRight),
            home: take(Key::Home),
            end: take(Key::End),
            page_down: take(Key::PageDown),
            page_up: take(Key::PageUp),
            enter: take(Key::Enter),
            escape: take(Key::Escape),
            copy,
            menu,
        }
    });
    if keys.down || keys.up || keys.left || keys.right {
        // On the first frame the table holds focus its lock filter is not yet
        // in force, and egui has read the same arrow as a move to whatever
        // widget sits beside, above or below. The table keeps the key, so the
        // move is cancelled.
        ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
    }
    if keys.escape {
        // A table with nothing stood on would hold keys nothing acts on.
        ui.memory_mut(|memory| memory.surrender_focus(id));
        selection.clear();
        view.current_group = None;
        return false;
    }
    let group = cursor_group(arrangement, selection, view);
    // Copy and the menu act on the finding stood on; a group header has
    // neither.
    let stood_on = selection
        .listed
        .filter(|_| group.is_none())
        .and_then(|index| listed.row(index));
    if keys.copy
        && let Some(row) = &stood_on
    {
        intent.clipboard = Some(copy_of(row));
    }
    let raise_menu = keys.menu && stood_on.is_some();
    // Space opens and closes the header stood on. On a finding it is not the
    // table's key, and is left alone.
    let space =
        group.is_some() && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Space));
    let step = isize::from(keys.down) - isize::from(keys.up);
    let moves = keys.home || keys.end || keys.page_down || keys.page_up || step != 0;
    if !(moves || keys.left || keys.right || keys.enter || space) {
        return raise_menu;
    }
    let at = cursor_line(arrangement, selection, group);
    let header = group.and_then(|group| arrangement.group(group));
    let pitch = CONSOLE_ROW_MIN_HEIGHT + ui.spacing().item_spacing.y;
    // A page is the lines the body showed whole, less one, so the line a page
    // key leaves from is still on screen after it.
    let per_page = ((body.height / pitch).floor() as usize)
        .saturating_sub(1)
        .max(1);
    let next = if keys.home {
        arrangement.step_line(None, 1)
    } else if keys.end {
        arrangement.step_line(None, -1)
    } else if keys.page_down {
        arrangement.page_line(at, per_page, true)
    } else if keys.page_up {
        arrangement.page_line(at, per_page, false)
    } else if step != 0 {
        arrangement.step_line(at, step)
    } else if keys.left {
        // As in a tree: Left closes an open header, and goes from a finding
        // to its group's header.
        match header {
            Some(header) => {
                view.collapse(&header.label, true);
                None
            }
            None => selection
                .listed
                .and_then(|index| arrangement.group_of(index))
                .and_then(|group| arrangement.header_line(group)),
        }
    } else if keys.right {
        // Right opens a closed header, and goes into an open one.
        match (header, at) {
            (Some(header), _) if header.collapsed => {
                view.collapse(&header.label, false);
                None
            }
            (Some(_), Some(line)) => {
                Some(line + 1).filter(|line| matches!(arrangement.line(*line), Some(Line::Row(_))))
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some(next) = next {
        stand_on(next, listed, arrangement, view, selection);
    }
    if !(keys.enter || space) {
        return raise_menu;
    }
    // Enter and Space act where the keyboard stands once it has moved.
    let group = if next.is_some() {
        cursor_group(arrangement, selection, view)
    } else {
        group
    };
    if let Some(header) = group.and_then(|group| arrangement.group(group)) {
        view.collapse(&header.label, !header.collapsed);
    } else if keys.enter
        && let Some(row) = selection.listed.and_then(|index| listed.row(index))
        && let Some(route) = row.route
        && route_refusal(state, &route).is_none()
    {
        intent.route = Some(route);
        // Enter goes where the finding is, and the table lets go of the
        // keyboard; a canvas the route lands on takes it.
        ui.memory_mut(|memory| memory.surrender_focus(id));
    }
    raise_menu
}

/// Whether following `route` lands on a drawing canvas.
///
/// Such a finding is followed to act on what it names — delete it, wire it,
/// rotate it — and the canvas's keys act only while it holds the keyboard, so
/// the canvas is asked to take it. A run's dataset and the documents the other
/// routes open are not canvases.
const fn lands_on_canvas(route: &DiagnosticRoute) -> bool {
    matches!(
        route,
        DiagnosticRoute::Anchor(
            LogAnchor::Schematic { .. } | LogAnchor::Symbol { .. } | LogAnchor::Simulation { .. }
        ) | DiagnosticRoute::SheetOverflow {
            step: OverflowStep::ShowFirst,
            ..
        } | DiagnosticRoute::PartsNeedingModel { .. }
            | DiagnosticRoute::MarkNoConnect { .. }
            | DiagnosticRoute::ConnectToSupply { .. }
            | DiagnosticRoute::UpdateSymbolPins { .. }
    )
}

/// Why a row carrying `route` cannot be followed, or `None` if it can.
///
/// What a route names can have gone since the finding was made, an anchor's
/// objects by name and the rest's documents, analyses and parts by identity,
/// and a route that changes what it lands on can meet a document that cannot
/// be changed here. Each is asked of the shell, which reads the target as
/// following the route would.
pub(super) fn route_refusal(state: &impl ConsoleHost, route: &DiagnosticRoute) -> Option<String> {
    match route {
        DiagnosticRoute::Anchor(anchor) => state.log_anchor_refusal(anchor),
        _ => state.diagnostic_route_refusal(route),
    }
}

/// What the page says under the rows when something qualifies all of them:
/// a check that cannot run, in its producer's words, since "some checks
/// cannot run" alone leaves the reader nothing to repair. A stale finding
/// needs no note: its row says Stale in the severity column, draws faint, and
/// states what moved under it in its own tooltip.
fn note(listed: &DiagnosticListing<'_>) -> Option<String> {
    listed.unavailable().map(|reason| {
        format!("Some checks cannot run: {reason}. The findings listed are what the rest reported.")
    })
}

/// The height `note` takes, wrapped at the width of the page's text column. A
/// reason is the producer's own words and can run to more than one line, and
/// a note reserved one line would be pushed off the bottom of the dock by the
/// rows over it.
fn note_height(ui: &Ui, note: &str) -> f32 {
    ui.painter()
        .layout(
            note.to_owned(),
            theme::mono(CONSOLE_FONT_SIZE, FontWeight::Regular),
            egui::Color32::WHITE,
            (ui.available_width() - 2.0 * CONSOLE_BODY_PADDING_X).max(0.0),
        )
        .size()
        .y
        .max(CONSOLE_ROW_MIN_HEIGHT)
}

/// What the page says when it has nothing to list. "Nothing is wrong" and
/// "nothing has been checked" are different claims and only one of them can
/// be made honestly at a time.
fn empty_state(reason: &EmptyReason) -> String {
    match reason {
        EmptyReason::NoProject => "No project is open.".to_owned(),
        EmptyReason::NothingRan => {
            "Nothing has been checked. Run the checks to list what they find.".to_owned()
        }
        EmptyReason::Unavailable(reason) => format!("The checks cannot run: {reason}"),
        EmptyReason::OutOfDate => {
            "No findings when last checked. The design has changed since.".to_owned()
        }
        EmptyReason::NoFindings => "No findings.".to_owned(),
    }
}

/// One severity word, with its state said in front of it when the finding is
/// not about the design as it stands, and with a waiver said where one is
/// recorded — a waived finding is a decision, and the page says so.
///
/// A finding whose inputs moved is stale; one whose inputs cannot be read at
/// all is not known to be stale, and says that it is not checked instead.
pub fn severity_cell(row: &DiagnosticRow<'_>) -> String {
    let severity = row.level.display_name();
    match (&row.standing, row.waived()) {
        (RowStanding::Current, false) => severity.to_owned(),
        (RowStanding::Current, true) => format!("Waived {severity}"),
        (RowStanding::Stale(_), _) => format!("Stale {severity}"),
        (RowStanding::Unavailable(_), _) => format!("Unchecked {severity}"),
    }
}

/// The mark a row carries in its gutter. Every severity has one, so a column
/// of marks reads as a column of severities. A waived finding keeps the shape
/// of its severity without its colour: it is still an error, and it is not
/// counted against the design, and a red cross would say only the first.
fn row_mark(row: &DiagnosticRow<'_>) -> RowMark {
    match (row.current(), row.waived()) {
        (false, _) => RowMark::None,
        (true, true) => RowMark::Waived(level_shape(row.level)),
        (true, false) => match row.level {
            DiagnosticLevel::Critical | DiagnosticLevel::Error => {
                RowMark::Problem(Problem::Failure)
            }
            DiagnosticLevel::Warning => RowMark::Problem(Problem::Warning),
            DiagnosticLevel::Info => RowMark::Info,
            DiagnosticLevel::Hint => RowMark::Hint,
        },
    }
}

/// One row as text, tab-separated in the column order the grid prints — the
/// shape that pastes into a sheet or a report as a row rather than as a
/// sentence somebody has to take apart again.
///
/// The waiver covering the finding follows, as the last column: a waived
/// finding pasted into a review without who accepted it and why is a finding
/// the review cannot audit.
pub fn copy_of(row: &DiagnosticRow<'_>) -> String {
    let severity = severity_cell(row);
    let waiver = row.suppression.map(waiver_text).unwrap_or_default();
    [
        severity.as_str(),
        row.code,
        row.subject.as_str(),
        producer_name(row.producer).as_ref(),
        row.location.as_str(),
        row.message,
        waiver.as_str(),
    ]
    .map(tsv_field)
    .join("\t")
}

/// The waiver covering a finding: why it was accepted, by whom and when. The
/// time is UTC, so a library mailed across a border states one time for one
/// decision.
pub fn waiver_text(waiver: &rspice_vocabulary::diagnostics::DiagnosticSuppression) -> String {
    format!(
        "{} \u{00b7} {} \u{00b7} {}",
        waiver.reason,
        waiver.author,
        crate::time_compat::utc_stamp(waiver.waived_at_ms)
    )
}

/// Each producer the product has, with what the reader knows it by.
const PRODUCERS: &[(&str, &str)] = &[
    ("rspice.veriloga.compiler", "Verilog-A compiler"),
    ("rspice.veriloga.compiler-worker", "Verilog-A compiler"),
    ("rspice.veriloga.browser-worker", "Verilog-A compiler"),
    ("rspice.veriloga.bundle", "Verilog-A source"),
    ("rspice.veriloga.build-profile", "Build settings"),
    ("rspice.veriloga.interface", "Verilog-A interface"),
    ("rspice.veriloga.specialist", "Verilog-A checks"),
    ("rspice.netlist.parser", "Netlist"),
    ("rspice.netlist.semantic", "Netlist"),
    ("rspice.netlist.generator", "Netlist generator"),
    ("rspice.design.rules", "Design rules"),
    ("rspice.design.drc", "Design rules"),
    ("rspice.design.rule-deck", "Rule deck"),
    ("rspice.design.waivers", "Waivers"),
    ("rspice.design.symbol.pins", "Symbol pins"),
    ("rspice.text.lettering", "Lettering"),
    ("rspice.design.drawing-sheet", "Drawing sheet"),
    ("rspice.diagnostics", "Diagnostics"),
    ("rspice.simulation.run", "Simulation"),
    ("rspice.simulation.preflight", "Run check"),
    ("rspice.models.binding", "Model binding"),
    ("rspice.engine.convergence", "Convergence"),
    ("rspice.engine.elaboration", "Circuit setup"),
    ("rspice.engine.model", "Circuit setup"),
    ("rspice.engine.timestep", "Time step"),
    ("rspice.engine.measure", "Measurements"),
    ("rspice.engine.boundary", "Simulator"),
    ("rspice.engine.hdl", "HDL"),
    ("rspice.engine.assert", "Assertions"),
];

/// What a producer is called in the table: its dotted identity stays the
/// filter key and travels with the finding, and the reader sees the part of
/// the product that spoke. An identity outside this table reads as its own
/// words, without the product prefix.
pub(crate) fn producer_name(producer: &str) -> Cow<'_, str> {
    (PRODUCERS.iter())
        .find(|(identity, _)| *identity == producer)
        .map_or_else(
            || {
                let words = producer.strip_prefix("rspice.").unwrap_or(producer);
                Cow::Owned(words.replace(['.', '-', '_'], " "))
            },
            |(_, name)| Cow::Borrowed(*name),
        )
}

/// The heading of the copied waiver column.
const WAIVER_COLUMN: &str = "Waiver";

/// One field of tab-separated text, quoted the way spreadsheets write and
/// read it: a field holding a tab, a line break or a quote is wrapped in
/// quotes, with each quote inside it doubled. A message that spans lines is
/// then still one cell when it is pasted, rather than a row break and a
/// column shift.
fn tsv_field(text: &str) -> Cow<'_, str> {
    if text.contains(['\t', '\n', '\r', '"']) {
        Cow::Owned(format!("\"{}\"", text.replace('"', "\"\"")))
    } else {
        Cow::Borrowed(text)
    }
}

/// Every listed row, with the heading the columns carry. Listed means what
/// the filters admit, so a collapsed group's findings are copied too: the
/// count on the button that copies them says so.
pub fn copy_of_listed(listed: &DiagnosticListing<'_>, arrangement: &Arrangement) -> String {
    let mut text = ProblemColumn::ALL
        .iter()
        .map(|column| column.label())
        .chain([WAIVER_COLUMN])
        .collect::<Vec<_>>()
        .join("\t");
    for index in arrangement.listed_rows() {
        if let Some(row) = listed.row(index) {
            text.push('\n');
            text.push_str(&copy_of(&row));
        }
    }
    text
}

/// The shape a severity is marked with: a cross for what stops the design, a
/// triangle for a warning, and the note's `i` for an advisory below that.
const fn level_shape(level: DiagnosticLevel) -> StatusMark {
    match level {
        DiagnosticLevel::Critical | DiagnosticLevel::Error => StatusMark::Failure,
        DiagnosticLevel::Warning => StatusMark::Warning,
        DiagnosticLevel::Info | DiagnosticLevel::Hint => StatusMark::Info,
    }
}

#[cfg(test)]
mod producer_name_tests {
    use super::producer_name;

    #[test]
    fn a_producer_without_a_name_is_still_written_as_words() {
        assert_eq!(producer_name("rspice.some-new_tool"), "some new tool");
    }
}
