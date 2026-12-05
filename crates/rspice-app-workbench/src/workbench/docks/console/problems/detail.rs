//! Everything about the current finding that will not fit in its row.
//!
//! The grid prints one line per finding, which is what makes a release-scale
//! list readable; this is where the finding that the reader stopped on says
//! the rest. It states the message in full, the rule and producer that raised
//! it, the waiver covering it where one is recorded, where its batch stands
//! against the live design, and the other places it names.
//!
//! Each verb here is drawn only where it leads somewhere: no Follow for a
//! finding with nowhere to go, no Explain where the rule has no prose of its
//! own, and no fix where the producer offered no edits. A control that cannot
//! do what it says is worse than no control.

use std::sync::Arc;

use egui::{Ui, Vec2};

use super::super::{CONSOLE_COLUMN_GAP, CONSOLE_FONT_SIZE, padded};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Button;
use crate::workbench::app_state::diagnostic_store::DiagnosticRoute;
use crate::workbench::app_state::diagnostic_store::listing::DiagnosticRow;
use crate::workbench::app_state::session::shortcuts::report_escape_owner;
use crate::workbench::app_state::waivers::WaiverAction;
use crate::workbench::state::problems_view::WaiverDraft;

/// The height of the verb row above the detail lines.
const ACTION_ROW_HEIGHT: f32 = 24.0;

/// The space between the rule over the region and its verbs.
const RULE_GAP: f32 = 3.0;

/// The space between two of the region's lines.
const LINE_GAP: f32 = 1.0;

/// The detail region's share of the page, in lines of its own face.
const MIN_DETAIL_LINES: f32 = 2.0;
const MAX_DETAIL_LINES: f32 = 6.0;
const DETAIL_SHARE: f32 = 0.38;

/// Where each of last frame's lines ended, below the top of the lines: what
/// this frame sizes the lines' view by.
#[derive(Debug, Clone, Default, PartialEq)]
struct LineEnds(Vec<f32>);

impl LineEnds {
    fn id() -> egui::Id {
        egui::Id::new("workbench.problems.detail.ends")
    }
}

/// What the reader asked the page to do with the current finding.
#[derive(Debug, Clone, Default)]
pub(super) struct DetailActions {
    pub(super) follow: bool,
    pub(super) copy_row: bool,
    pub(super) copy_listed: bool,
    /// Whether the reader asked for, or asked to stop seeing, the rule's own
    /// words.
    pub(super) explain: bool,
    /// The fix the producer offered, where the reader asked to apply it.
    pub(super) quick_fix: bool,
    /// A related place the reader asked to go to.
    pub(super) related: Option<DiagnosticRoute>,
    /// Where one of the producer's own verbs goes, where the reader pressed
    /// one.
    pub(super) verb: Option<DiagnosticRoute>,
    /// What the reader asked to do about the finding's waiver.
    pub(super) waiver: Option<WaiverStep>,
}

/// One step of waiving a finding, or of taking a waiver away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaiverStep {
    /// Ask for the reason, in place of the verbs.
    Begin,
    /// Record the waiver for the reason typed.
    Record,
    /// Abandon the waiver being written.
    Cancel,
    /// Take the waiver covering the finding away, or delete a stored one
    /// that does nothing.
    Remove,
}

/// The verb that acts on a finding's waiver, as the grid's menu and the
/// detail region both print it.
pub(super) const fn waiver_verb(action: &WaiverAction) -> &'static str {
    match action {
        WaiverAction::Waive(_) => "Waive\u{2026}",
        WaiverAction::Remove(_) => "Remove waiver",
        WaiverAction::Delete(_) => "Delete waiver",
    }
}

/// What the verb for `action` does when it is pressed.
pub(super) const fn waiver_step(action: &WaiverAction) -> WaiverStep {
    match action {
        WaiverAction::Waive(_) => WaiverStep::Begin,
        WaiverAction::Remove(_) | WaiverAction::Delete(_) => WaiverStep::Remove,
    }
}

/// What the copy-everything verb copies.
#[derive(Debug, Clone, Copy)]
pub(super) struct Listed {
    /// The findings the filters admit.
    pub(super) count: usize,
    /// Whether some of them are in collapsed groups, and so are copied
    /// without being printed.
    pub(super) collapsed: bool,
}

/// The height of one line of the region's face.
fn line_height(ui: &Ui) -> f32 {
    ui.fonts_mut(|fonts| fonts.row_height(&theme::mono(CONSOLE_FONT_SIZE, FontWeight::Regular)))
}

/// How tall the detail region is in `room`, the height the page can give it,
/// or `None` where it does not fit: its rule, its verbs and one whole line
/// of the finding. A region that would cut its verbs or its first line in
/// half yields its room to the table instead.
///
/// The lines are counted with the gap between them, so a region sized for
/// two lines shows two: counted without it, the second line came up a point
/// short and was left to the scroll.
pub(super) fn height(ui: &Ui, room: f32) -> Option<f32> {
    let pitch = line_height(ui) + LINE_GAP;
    let chrome = RULE_GAP + ACTION_ROW_HEIGHT;
    let fits = ((room - chrome + LINE_GAP) / pitch).floor();
    if fits < 1.0 {
        return None;
    }
    let share = (room * DETAIL_SHARE / pitch)
        .floor()
        .clamp(MIN_DETAIL_LINES, MAX_DETAIL_LINES);
    Some(chrome + share.min(fits) * pitch - LINE_GAP)
}

/// How tall the view of the region's lines is in `room`: all of it where
/// every line fits, and otherwise down to the end of the last line that fits
/// whole, so the view's edge never cuts a line and the rest scrolls into it.
/// `ends` are last frame's; with none yet, the view is whole lines of the
/// region's face.
fn view_height(ui: &Ui, room: f32, ends: &[f32]) -> f32 {
    if ends.last().is_some_and(|last| *last <= room + 0.5) {
        return room;
    }
    let whole = ends
        .iter()
        .copied()
        .filter(|end| *end <= room + 0.5)
        .fold(0.0, f32::max);
    if whole > 0.0 {
        whole
    } else {
        let pitch = line_height(ui) + LINE_GAP;
        (((room + LINE_GAP) / pitch).floor() * pitch - LINE_GAP).max(0.0)
    }
}

/// Draw the region for the current finding.
///
/// `refusal` is why its route cannot be followed, where the page checked and
/// found one; `listed` is what the filters are listing, which is what the
/// copy-everything verb promises to copy; `waiving` is the waiver being
/// written for this finding, which asks for its reason in place of the verbs;
/// `waiver_refusal` is why its waiver cannot be changed here, which disables
/// the verb and is stated beside the finding.
pub(super) fn detail(
    ui: &mut Ui,
    row: &DiagnosticRow<'_>,
    explaining: bool,
    listed: Listed,
    refusal: Option<&str>,
    waiving: Option<&mut WaiverDraft>,
    waiver_refusal: Option<&str>,
) -> DetailActions {
    let tokens = Tokens::get(ui.ctx());
    let mut actions = DetailActions::default();
    // The rule runs from side to side of the dock, as the table's rows do;
    // what is under it stands in the page's text column.
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.max_rect().top(),
        egui::Stroke::new(1.0, tokens.color.border),
    );
    ui.add_space(RULE_GAP);
    padded(ui, |ui| {
        verbs(
            ui,
            row,
            explaining,
            listed,
            refusal,
            waiving,
            waiver_refusal,
            &mut actions,
        );
        lines(ui, row, explaining, refusal, waiver_refusal, &mut actions);
    });
    actions
}

/// The verb row: what can be done with the current finding, or the reason
/// field of the waiver being written for it.
fn verbs(
    ui: &mut Ui,
    row: &DiagnosticRow<'_>,
    explaining: bool,
    listed: Listed,
    refusal: Option<&str>,
    waiving: Option<&mut WaiverDraft>,
    waiver_refusal: Option<&str>,
    actions: &mut DetailActions,
) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), ACTION_ROW_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // A waiver is asked for where the finding is read, not in a
            // dialog over it: the reason takes the verbs' place until it is
            // recorded or abandoned.
            if let Some(draft) = waiving {
                actions.waiver = waiver_reason(ui, draft);
                return;
            }
            // A producer that names its own verbs has them drawn in Follow's
            // place, the first going where following the finding goes. Only
            // that one can be refused here; the rest are found again when
            // they are pressed.
            if let Some((follow, rest)) = row.verbs.split_first() {
                if refusal.is_none() {
                    actions.follow = verb(ui, &follow.label, &follow.description);
                }
                for other in rest {
                    if verb(ui, &other.label, &other.description) {
                        actions.verb = Some(other.route.clone());
                    }
                }
            } else if row.route.is_some() && refusal.is_none() {
                actions.follow = verb(ui, "Follow", "Follow this finding to where it is");
            }
            actions.copy_row = Button::new("Copy row").compact().show(ui).clicked();
            // The count is what the filters list, collapsed groups included,
            // and that is what is copied; where a collapsed group keeps some
            // of it off screen, the verb says so.
            let copies = if listed.collapsed {
                "Copy every listed finding, collapsed groups included"
            } else {
                "Copy every listed finding"
            };
            let copy = Button::new(&format!("Copy {} listed", listed.count))
                .compact()
                .accessible_label(copies)
                .show(ui);
            actions.copy_listed = if listed.collapsed {
                copy.on_hover_text(copies)
            } else {
                copy
            }
            .clicked();
            if !row.rule.is_empty() {
                actions.explain = Button::new(if explaining { "Hide rule" } else { "Explain" })
                    .compact()
                    .accessible_label(if explaining {
                        "Stop stating this rule"
                    } else {
                        "State this rule in its own words"
                    })
                    .show(ui)
                    .clicked();
            }
            // Only the producer that offered the edits can apply them, and the
            // netlist editor is the one that does. A fix offered by anything
            // else would need its own owner to apply it, so nothing is drawn
            // for it rather than a verb that fails when it is pressed.
            if let Some(fix) = applicable_fix(row) {
                actions.quick_fix = Button::new(&fix.label)
                    .compact()
                    .accessible_label(&format!("Apply the fix: {}", fix.label))
                    .show(ui)
                    .clicked();
            }
            // Offered only where the producer said a waiver is possible: a
            // current design-rule finding whose rule may be waived, or a
            // stored waiver that does nothing. Disabled where the document
            // that stores it cannot be edited here, which the region says.
            if let Some(action) = row.waiver_action
                && Button::new(waiver_verb(action))
                    .compact()
                    .enabled(waiver_refusal.is_none())
                    .show(ui)
                    .clicked()
            {
                actions.waiver = Some(waiver_step(action));
            }
        },
    );
}

/// One verb of the row, named `label` and described to a screen reader as
/// `description`. Returns whether it was pressed.
fn verb(ui: &mut Ui, label: &str, description: &str) -> bool {
    Button::new(label)
        .compact()
        .accessible_label(description)
        .show(ui)
        .clicked()
}

/// Everything the finding says, under the verbs, in a view that scrolls.
///
/// The view ends where a line ends: in a region shorter than what it holds,
/// the line the bottom would have cut is left to the scroll, and the space it
/// would have taken stays empty above the dock's foot.
fn lines(
    ui: &mut Ui,
    row: &DiagnosticRow<'_>,
    explaining: bool,
    refusal: Option<&str>,
    waiver_refusal: Option<&str>,
    actions: &mut DetailActions,
) {
    let tokens = Tokens::get(ui.ctx());
    let previous: LineEnds = ui
        .ctx()
        .data(|data| data.get_temp(LineEnds::id()))
        .unwrap_or_default();
    let view = view_height(ui, ui.available_height(), &previous.0);
    let mut ends = Ends::default();
    egui::ScrollArea::vertical()
        .id_salt("workbench.problems.detail")
        // The dock's width, not the widest line's, so its bar sits at the
        // dock's edge with the table's rather than beside the text.
        .auto_shrink([false, true])
        .max_height(view)
        .min_scrolled_height(0.0)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = LINE_GAP;
            ends.top = ui.min_rect().top();
            let ends = &mut ends;
            line(
                ui,
                ends,
                row.message,
                tokens.color.text,
                FontWeight::Regular,
            );
            if explaining && !row.rule.is_empty() {
                line(
                    ui,
                    ends,
                    row.rule,
                    tokens.color.text_dim,
                    FontWeight::Regular,
                );
            }
            if !row.details.is_empty() {
                line(
                    ui,
                    ends,
                    row.details,
                    tokens.color.text_dim,
                    FontWeight::Regular,
                );
            }
            line(
                ui,
                ends,
                &rule_reference(row),
                tokens.color.text_faint,
                FontWeight::Medium,
            );
            if let Some(waiver) = row.suppression {
                line(
                    ui,
                    ends,
                    &format!("Waived \u{00b7} {}", waiver_text(waiver)),
                    tokens.color.text_faint,
                    FontWeight::Medium,
                );
            }
            if let Some(standing) = standing(row) {
                line(
                    ui,
                    ends,
                    &standing,
                    tokens.color.text_faint,
                    FontWeight::Medium,
                );
            }
            if let Some(refusal) = refusal {
                line(
                    ui,
                    ends,
                    refusal,
                    tokens.color.text_faint,
                    FontWeight::Medium,
                );
            }
            if row.waiver_action.is_some()
                && let Some(refusal) = waiver_refusal
            {
                line(
                    ui,
                    ends,
                    refusal,
                    tokens.color.text_faint,
                    FontWeight::Medium,
                );
            }
            for related in row.related {
                let route = related_route(row, related);
                if related_line(ui, ends, related, route.as_ref()) {
                    actions.related = route;
                }
            }
            // Each other object the finding involves, by the name it is drawn
            // with and what it is to the finding, followed the way the row is.
            for place in row.related_places {
                let route = row.place_route(place);
                if place_line(ui, ends, &place.label, route.is_some()) {
                    actions.related = route;
                }
            }
            // The line of the run's log that states it. What a run logged
            // does not move under an edit, so a stale finding offers it too.
            if let Some(place) = row.log_place
                && place_line(ui, ends, &place.label(), true)
            {
                actions.related = Some(place.route());
            }
        });
    // The next frame sizes the view by where these lines ended. A change is
    // drawn again at once, so a view sized for other lines lasts one frame.
    let ends = LineEnds(ends.ends);
    if ends != previous {
        ui.ctx()
            .data_mut(|data| data.insert_temp(LineEnds::id(), ends));
        ui.ctx().request_repaint();
    }
}

/// Where the region's lines end, as they are drawn, below `top`, the top of
/// the first.
#[derive(Debug, Default)]
struct Ends {
    top: f32,
    ends: Vec<f32>,
}

impl Ends {
    /// Every row of a laid-out text drawn in `rect`.
    fn text(&mut self, rect: egui::Rect, galley: &egui::Galley) {
        self.ends.extend(
            galley
                .rows
                .iter()
                .map(|row| rect.top() + row.rect().bottom() - self.top),
        );
    }

    /// A line drawn in `rect` that is not text alone: a verb beside a place.
    fn line(&mut self, rect: egui::Rect) {
        self.ends.push(rect.bottom() - self.top);
    }
}

/// The rule the finding is an instance of, and who reported it.
///
/// A design rule is named the way the rule table names it — its title, then
/// its code — so the reader has the name they look it up by and the code a
/// deck and a waiver store it under. A finding whose code is not a design
/// rule's, a parser's or a run's, is named by its code alone.
fn rule_reference(row: &DiagnosticRow<'_>) -> String {
    match rspice_design::drc::DrcViolationType::from_rule_code(row.code) {
        Some(rule) => format!(
            "{} \u{00b7} {} \u{00b7} {}",
            rule.rule().title,
            row.code,
            super::producer_name(row.producer)
        ),
        None => format!(
            "Rule {} \u{00b7} {}",
            row.code,
            super::producer_name(row.producer)
        ),
    }
}

/// The reason field of a waiver being written, and its two verbs. Enter
/// records it and Escape abandons it, as the verbs beside it do.
fn waiver_reason(ui: &mut Ui, draft: &mut WaiverDraft) -> Option<WaiverStep> {
    let tokens = Tokens::get(ui.ctx());
    let given = !draft.reason.trim().is_empty();
    let record = Button::new("Waive")
        .compact()
        .enabled(given)
        .accessible_label("Record the waiver for this reason");
    let cancel = Button::new("Cancel")
        .compact()
        .accessible_label("Abandon this waiver");
    ui.label(
        egui::RichText::new("Reason")
            .font(theme::mono(CONSOLE_FONT_SIZE, FontWeight::Medium))
            .color(tokens.color.text_dim),
    );
    // The field takes what the verbs leave, so the reason is read whole.
    let verbs =
        record.measured_width(ui) + cancel.measured_width(ui) + 2.0 * ui.spacing().item_spacing.x;
    let response = ui.add_sized(
        [
            (ui.available_width() - verbs).max(0.0),
            tokens.metrics.ctl_h,
        ],
        egui::TextEdit::singleline(&mut draft.reason)
            .id(egui::Id::new("workbench.problems.waiver-reason"))
            .hint_text("why this finding is accepted")
            .font(theme::field_mono()),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label("Reason for waiving this finding");
    });
    if std::mem::take(&mut draft.focus) {
        response.request_focus();
    }
    report_escape_owner(&response);
    let mut step = None;
    if response.lost_focus() {
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            step = Some(WaiverStep::Cancel);
        } else if given && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            step = Some(WaiverStep::Record);
        }
    }
    if record.show(ui).clicked() {
        step = Some(WaiverStep::Record);
    }
    if cancel.show(ui).clicked() {
        step = Some(WaiverStep::Cancel);
    }
    step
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

/// Where the current finding's batch stands, where that is not simply current,
/// and why. "Stale" alone left the reader to guess what to re-run; a current
/// finding is the normal case and says nothing, so the line appears only when
/// it has something to say.
///
/// The reason is the producer's own clause and is printed as it stands: the
/// page appending words of its own to it is how a source reason came to read
/// "… since this was reported moved".
fn standing(row: &DiagnosticRow<'_>) -> Option<String> {
    use crate::workbench::app_state::diagnostic_store::listing::RowStanding;
    match &row.standing {
        RowStanding::Current => None,
        RowStanding::Stale(reason) => Some(format!("Stale · {reason}")),
        RowStanding::Unavailable(reason) => Some(format!("Cannot be evaluated · {reason}")),
    }
}

/// The fix the page can actually apply for this finding, if any.
///
/// Only a current finding offers one. A fix is a range of the text it was
/// computed against, and a finding that no longer describes the text has no
/// range of the text in front of the reader to offer.
fn applicable_fix<'a>(
    row: &'a DiagnosticRow<'_>,
) -> Option<&'a rspice_vocabulary::diagnostics::CanonicalQuickFix> {
    (row.current() && matches!(row.route, Some(DiagnosticRoute::NetlistDiagnostic(_))))
        .then(|| row.quick_fixes.first())
        .flatten()
}

/// Where a related place is, and how to get there.
///
/// Only a finding whose own route names a source bundle can say which editor
/// holds the document a related location names; without that the location is
/// still stated, as text, rather than offered as a jump that would land
/// somewhere else. A source finding's places are one-based, so a zero line
/// or column is one the finding did not name.
fn related_route(
    row: &DiagnosticRow<'_>,
    related: &rspice_vocabulary::diagnostics::DiagnosticRelatedLocation,
) -> Option<DiagnosticRoute> {
    match &row.route {
        Some(DiagnosticRoute::CodeDocument { bundle, .. }) => Some(DiagnosticRoute::CodeDocument {
            bundle: *bundle,
            logical_path: Arc::from(related.document_id.as_str()),
            line: related
                .range
                .map(|range| range.start.line)
                .filter(|line| *line > 0),
            column: related
                .range
                .map(|range| range.start.column)
                .filter(|column| *column > 0),
        }),
        Some(
            DiagnosticRoute::Anchor(_)
            | DiagnosticRoute::NetlistDiagnostic(_)
            | DiagnosticRoute::DeckPlace { .. }
            | DiagnosticRoute::Repair(_)
            | DiagnosticRoute::RunLogLine { .. }
            | DiagnosticRoute::SheetOverflow { .. }
            | DiagnosticRoute::PartsNeedingModel { .. }
            | DiagnosticRoute::MarkNoConnect { .. },
        )
        | None => None,
    }
}

/// One related place, `route` being how to go there when it can be
/// followed. Returns true when the reader asked to go there.
///
/// A place in a source document is numbered as its editor numbers it, from
/// one; any other place is numbered from zero and shown from one.
fn related_line(
    ui: &mut Ui,
    ends: &mut Ends,
    related: &rspice_vocabulary::diagnostics::DiagnosticRelatedLocation,
    route: Option<&DiagnosticRoute>,
) -> bool {
    let position = match route {
        Some(DiagnosticRoute::CodeDocument { line, .. }) => {
            line.map_or_else(String::new, |line| format!(" · line {line}"))
        }
        _ => related.range.map_or_else(String::new, |range| {
            format!(" · line {}", range.start.line + 1)
        }),
    };
    let text = format!("{}{position} · {}", related.document_id, related.message);
    place_line(ui, ends, &text, route.is_some())
}

/// One place the finding names, with a verb to go there where it can be
/// followed. Returns true when the reader asked to go there.
fn place_line(ui: &mut Ui, ends: &mut Ends, text: &str, followable: bool) -> bool {
    let tokens = Tokens::get(ui.ctx());
    if !followable {
        line(ui, ends, text, tokens.color.text_faint, FontWeight::Regular);
        return false;
    }
    let mut followed = false;
    let placed = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = CONSOLE_COLUMN_GAP;
        followed = Button::new("Go")
            .compact()
            .accessible_label(&format!("Go to {text}"))
            .show(ui)
            .clicked();
        // The verb and its place are one line, ended by the taller of the two.
        line(
            ui,
            &mut Ends::default(),
            text,
            tokens.color.text_dim,
            FontWeight::Regular,
        );
    });
    ends.line(placed.response.rect);
    followed
}

/// One line of detail, in the page's own face, wrapped at the region's width.
/// Where each of its rows ends is added to `ends`.
fn line(ui: &mut Ui, ends: &mut Ends, text: &str, color: egui::Color32, weight: FontWeight) {
    if text.is_empty() {
        return;
    }
    let (drawn, galley) =
        rspice_ui_kit::text::user_text(ui, text, theme::mono(CONSOLE_FONT_SIZE, weight), color);
    ends.text(drawn.rect, &galley);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::app_state::diagnostic_store::listing::RowStanding;
    use rspice_vocabulary::diagnostics::{DiagnosticPosition, DiagnosticRange};

    fn related() -> rspice_vocabulary::diagnostics::DiagnosticRelatedLocation {
        rspice_vocabulary::diagnostics::DiagnosticRelatedLocation {
            document_id: "models/opamp.va".to_owned(),
            range: Some(DiagnosticRange {
                start: DiagnosticPosition {
                    line: 41,
                    column: 5,
                    byte_offset: 0,
                },
                end: DiagnosticPosition {
                    line: 41,
                    column: 9,
                    byte_offset: 4,
                },
            }),
            message: "first declared here".to_owned(),
        }
    }

    fn row<'a>(route: Option<DiagnosticRoute>) -> DiagnosticRow<'a> {
        DiagnosticRow {
            id: uuid::Uuid::nil(),
            code: "VA-REDECLARED",
            producer: "rspice.veriloga.compiler",
            level: crate::workbench::app_state::diagnostic_store::DiagnosticLevel::Error,
            standing: RowStanding::Current,
            subject: String::new(),
            location: String::new(),
            message: "",
            details: "",
            rule: "",
            related: &[],
            related_places: &[],
            log_place: None,
            quick_fixes: &[],
            suppression: None,
            route,
            verbs: &[],
            waiver_action: None,
        }
    }

    /// A related place is followed through the editor that owns the finding's
    /// own document. A finding whose route names no source bundle has nothing
    /// to resolve the related document against, so the place is stated rather
    /// than offered as a jump that would land somewhere else.
    #[test]
    fn a_related_place_is_followable_only_through_the_bundle_that_owns_it() {
        let bundle = crate::state::ProjectSourceId::new();
        let route = related_route(
            &row(Some(DiagnosticRoute::CodeDocument {
                bundle,
                logical_path: Arc::from("models/top.va"),
                line: Some(7),
                column: Some(3),
            })),
            &related(),
        );
        assert_eq!(
            route,
            Some(DiagnosticRoute::CodeDocument {
                bundle,
                logical_path: Arc::from("models/opamp.va"),
                line: Some(41),
                column: Some(5),
            }),
            "the related document and its own line, in the finding's bundle",
        );

        for elsewhere in [
            None,
            Some(DiagnosticRoute::NetlistDiagnostic(uuid::Uuid::nil())),
            Some(DiagnosticRoute::Repair(
                crate::state::PreflightRemediation::DesignChecks,
            )),
        ] {
            assert_eq!(
                related_route(&row(elsewhere.clone()), &related()),
                None,
                "{elsewhere:?} names no bundle to resolve a related document in",
            );
        }
    }

    /// Only the netlist editor applies the edits a finding offers, so only a
    /// netlist finding carries a fix control.
    #[test]
    fn a_fix_is_applicable_only_where_its_owner_can_apply_it() {
        let fix = rspice_vocabulary::diagnostics::CanonicalQuickFix {
            fix_id: "fix".to_owned(),
            label: "Replace with nch".to_owned(),
            preferred: true,
            edits: Vec::new(),
        };
        let fixes = [fix];
        let mut netlist = row(Some(DiagnosticRoute::NetlistDiagnostic(uuid::Uuid::nil())));
        netlist.quick_fixes = &fixes;
        assert_eq!(
            applicable_fix(&netlist).map(|fix| fix.label.as_str()),
            Some("Replace with nch"),
        );

        // Once the text has moved on, the finding's range no longer names
        // the bytes in front of the reader, so it offers nothing to apply.
        netlist.standing =
            RowStanding::Stale("the source has been edited since this was reported".to_owned());
        assert!(
            applicable_fix(&netlist).is_none(),
            "a stale finding offers no fix, whatever route it still carries",
        );

        let mut source = row(Some(DiagnosticRoute::CodeDocument {
            bundle: crate::state::ProjectSourceId::new(),
            logical_path: Arc::from("models/top.va"),
            line: None,
            column: None,
        }));
        source.quick_fixes = &fixes;
        assert!(
            applicable_fix(&source).is_none(),
            "no owner outside the netlist editor can apply these edits yet",
        );
    }

    /// A design rule is referred to by the title and code the rule table
    /// gives it; anything else by its code.
    #[test]
    fn a_design_rule_is_referred_to_by_its_title_and_code() {
        let mut finding = row(None);
        finding.code = "DRC-FLOATING-NODE";
        finding.producer = "rspice.design.drc";
        assert_eq!(
            rule_reference(&finding),
            "Floating node \u{00b7} DRC-FLOATING-NODE \u{00b7} Design rules"
        );
        assert_eq!(
            rule_reference(&row(None)),
            "Rule VA-REDECLARED \u{00b7} Verilog-A compiler"
        );
    }
}
