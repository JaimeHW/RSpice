//! What a finding's row offers besides the click that follows it: its menu,
//! its tooltip, and the small popup a waiver asks for its reason in.
//!
//! The page has no region under its table, as the problem lists of VS Code,
//! KiCad's rule checker and Virtuoso's marker browser have none: the table
//! takes the whole page, and everything about a finding that does not fit in
//! its row is said where the row is. The tooltip states the finding in full;
//! the menu holds what can be done with it.
//!
//! Each verb is drawn only where it leads somewhere: no fix where the
//! producer offered no edits, no "Go to" where the finding names no other
//! place that can be reached, and no waiver verb where the rule may not be
//! waived. A control that cannot do what it says is worse than no control.

use std::sync::Arc;

use egui::Ui;

use super::super::{CONSOLE_BODY_PADDING_X, CONSOLE_COLUMN_GAP};
use crate::state::PreflightRemediation;
use crate::ui::theme;
use crate::ui::widgets::{Button, MenuRowReason, Problem};
use crate::workbench::app_state::diagnostic_store::DiagnosticRoute;
use crate::workbench::app_state::diagnostic_store::listing::{DiagnosticRow, RowStanding};
use crate::workbench::app_state::session::shortcuts::report_escape_owner;
use crate::workbench::app_state::waivers::WaiverAction;
use crate::workbench::state::problems_view::{ProblemColumn, WaiverDraft};

/// The width of the popup a waiver's reason is typed in.
const WAIVER_POPUP_WIDTH: f32 = 420.0;

/// What the reader chose from a finding's menu.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum RowChoice {
    /// One of the producer's own verbs, or another place the finding names.
    Go(DiagnosticRoute),
    /// Apply the edits the producer offered.
    Fix,
    /// Ask for the reason to waive the finding.
    Waive,
    /// Take the waiver covering the finding away, or delete a stored one that
    /// does nothing.
    RemoveWaiver,
    /// Copy the row.
    Copy,
    /// Copy every listed finding.
    CopyListed,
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

/// One step of the waiver being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaiverStep {
    /// Record the waiver for the reason typed.
    Record,
    /// Abandon it.
    Cancel,
}

/// The verb that acts on a finding's waiver, as its menu prints it.
const fn waiver_verb(action: &WaiverAction) -> &'static str {
    match action {
        WaiverAction::Waive(_) => "Waive\u{2026}",
        WaiverAction::Remove(_) => "Remove waiver",
        WaiverAction::Delete(_) => "Delete waiver",
    }
}

/// The rows of a finding's menu, in the order a reader looks for them: what
/// its producer offers to do about it, the other places it names, its
/// waiver, then copying.
///
/// Following the finding is not among them: a click on the row does that,
/// and the first of the producer's verbs is that click. `refusals` says why
/// the waiver cannot be changed here, why the fix cannot be applied, and why
/// a verb's or a place's route cannot be followed; each greys its row and
/// says why.
pub(super) fn menu(
    ui: &mut Ui,
    row: &DiagnosticRow<'_>,
    listed: Listed,
    refusals: &Refusals<'_>,
) -> Option<RowChoice> {
    let mut choice = None;
    let mut above = false;
    for verb in row.verbs.iter().skip(1) {
        above = true;
        let refusal = (refusals.route)(&verb.route);
        if described(ui, &verb.label, &verb.description, refusal.as_deref()) {
            choice = Some(RowChoice::Go(verb.route.clone()));
        }
    }
    // Only the producer that offered the edits can apply them, and the
    // netlist editor is the one that does. A fix offered by anything else
    // would need its own owner to apply it, so nothing is drawn for it rather
    // than a verb that fails when it is pressed.
    if let Some(fix) = applicable_fix(row) {
        above = true;
        if described(
            ui,
            &fix.label,
            &format!("Apply the fix: {}", fix.label),
            refusals.fix,
        ) {
            choice = Some(RowChoice::Fix);
        }
    }
    let places = places(row);
    if !places.is_empty() {
        above = true;
        crate::ui::widgets::menu_button(ui, "Go to", |ui| {
            for (label, route) in places {
                let refusal = (refusals.route)(&route);
                let pressed = ui.add_enabled(refusal.is_none(), egui::Button::new(label));
                let pressed = match refusal {
                    Some(refusal) => pressed.menu_row_reason(refusal),
                    None => pressed,
                };
                if pressed.clicked() {
                    choice = Some(RowChoice::Go(route));
                }
            }
        });
    }
    // Offered only where the producer said a waiver is possible: a current
    // design-rule finding whose rule may be waived, or a stored waiver that
    // does nothing. Greyed where the document that stores it cannot be edited
    // here, saying why.
    if let Some(action) = row.waiver_action {
        above = true;
        let verb = ui.add_enabled(
            refusals.waiver.is_none(),
            egui::Button::new(waiver_verb(action)),
        );
        let verb = match refusals.waiver {
            Some(refusal) => verb.menu_row_reason(refusal),
            None => verb,
        };
        if verb.clicked() {
            choice = Some(match action {
                WaiverAction::Waive(_) => RowChoice::Waive,
                WaiverAction::Remove(_) | WaiverAction::Delete(_) => RowChoice::RemoveWaiver,
            });
        }
    }
    if above {
        ui.separator();
    }
    if ui.button("Copy").clicked() {
        choice = Some(RowChoice::Copy);
    }
    // The count is what the filters list, collapsed groups included, and that
    // is what is copied; where a collapsed group keeps some of it off screen,
    // the verb says so.
    let copy = ui.button(format!("Copy {} listed", listed.count));
    let copy = if listed.collapsed {
        let copies = "Copy every listed finding, collapsed groups included";
        ui.ctx()
            .accesskit_node_builder(copy.id, |node| node.set_description(copies));
        copy.on_hover_text(copies)
    } else {
        copy
    };
    if copy.clicked() {
        choice = Some(RowChoice::CopyListed);
    }
    choice
}

/// Why the rows of a finding's menu cannot do what they say, each greying
/// its row: the waiver's verb, the fix, and a verb's or a place's route.
pub(super) struct Refusals<'a> {
    pub(super) waiver: Option<&'a str>,
    pub(super) fix: Option<&'a str>,
    pub(super) route: &'a dyn Fn(&DiagnosticRoute) -> Option<String>,
}

/// One row of the menu, named `label` and described to a screen reader as
/// `description`, greyed saying `refusal` while there is one. Returns
/// whether it was pressed.
fn described(ui: &mut Ui, label: &str, description: &str, refusal: Option<&str>) -> bool {
    let response = ui.add_enabled(refusal.is_none(), egui::Button::new(label));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_description(description));
    let response = match refusal {
        Some(refusal) => response.menu_row_reason(refusal),
        None => response,
    };
    response.clicked()
}

/// The other places the finding names that can be gone to, each with what
/// its "Go to" row says.
fn places(row: &DiagnosticRow<'_>) -> Vec<(String, DiagnosticRoute)> {
    let mut places = Vec::new();
    for related in row.related {
        if let Some(route) = related_route(row, related) {
            places.push((related_text(related, Some(&route)), route));
        }
    }
    // Each other object the finding involves, by the name it is drawn with
    // and what it is to the finding, followed the way the row is.
    for place in row.related_places {
        if let Some(route) = row.place_route(place) {
            places.push((place.label.clone(), route));
        }
    }
    // The line of the run's log that states it. What a run logged does not
    // move under an edit, so a stale finding offers it too.
    if let Some(place) = row.log_place {
        places.push((place.label(), place.route()));
    }
    places
}

/// Which of a finding's names its row prints whole, so that its tooltip need
/// not. The table drops the producer where it has little room, and cuts a
/// name longer than its column.
#[derive(Clone, Copy)]
pub(super) struct Printed {
    pub(super) code: bool,
    pub(super) producer: bool,
}

/// The whole finding, for a reader who stopped on its row: its message, then
/// what the row does not already say. That is what to do about it, the rule
/// it is an instance of in the rule's own words, then whatever qualifies it —
/// the waiver recorded against it, what moved under it, and why its route
/// cannot be followed (`refusal`). The places it names that cannot be gone to
/// are stated last; the menu offers the rest. Nothing is said twice.
pub(super) fn tooltip(row: &DiagnosticRow<'_>, printed: Printed, refusal: Option<&str>) -> String {
    let mut paragraphs = vec![row.message.to_owned()];
    paragraphs.extend(unsaid(&paragraphs, row.details));
    let rule = rule_reference(row, printed)
        .into_iter()
        .chain(unsaid(&paragraphs, row.rule))
        .collect::<Vec<_>>();
    if !rule.is_empty() {
        paragraphs.push(rule.join("\n"));
    }
    // A finding about a netlist that was never built is not about where the
    // Netlist workspace opens instead, which only the reader who follows it
    // asks.
    let refusal = refusal.filter(|_| {
        !matches!(
            row.route,
            Some(DiagnosticRoute::Repair(
                PreflightRemediation::NetlistSource { .. }
            ))
        )
    });
    let standing = row
        .suppression
        .map(|waiver| format!("Waived \u{00b7} {}", super::waiver_text(waiver)))
        .into_iter()
        .chain(standing(row))
        .chain(refusal.map(str::to_owned))
        .collect::<Vec<_>>();
    if !standing.is_empty() {
        paragraphs.push(standing.join("\n"));
    }
    let unreached = row
        .related
        .iter()
        .filter(|related| related_route(row, related).is_none())
        .map(|related| related_text(related, None))
        .chain(
            row.related_places
                .iter()
                .filter(|place| row.place_route(place).is_none())
                .map(|place| place.label.clone()),
        )
        .collect::<Vec<_>>();
    if !unreached.is_empty() {
        paragraphs.push(unreached.join("\n"));
    }
    paragraphs.join("\n\n")
}

/// `text` without the sentences `paragraphs` say already, each compared
/// without its case or the stop that ends it. `None` where they say it all.
fn unsaid(paragraphs: &[String], text: &str) -> Option<String> {
    let said = paragraphs.join("\n").to_lowercase();
    let left = sentences(text)
        .filter(|sentence| !said.contains(&sentence.trim_end_matches('.').to_lowercase()))
        .collect::<Vec<_>>()
        .join(" ");
    (!left.is_empty()).then_some(left)
}

/// The sentences of `text`: what a full stop ends where a capital begins the
/// next, so the stop in `e.g. a name` or `1.5 V` ends none.
fn sentences(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text.trim();
    std::iter::from_fn(move || {
        let end = rest
            .match_indices(". ")
            .map(|(at, _)| at + 1)
            .find(|end| rest[*end..].trim_start().starts_with(char::is_uppercase))
            .unwrap_or(rest.len());
        let (sentence, after) = rest.split_at(end);
        rest = after.trim_start();
        (!sentence.is_empty()).then_some(sentence)
    })
}

/// The rule the finding is an instance of, and who reported it, less what the
/// row prints. `None` where the row prints it all.
///
/// A design rule is named the way the rule table names it: by its title,
/// which no row prints, and its code, which a deck and a waiver store it
/// under. A finding whose code is not a design rule's, a parser's or a run's,
/// is named by its code alone.
fn rule_reference(row: &DiagnosticRow<'_>, printed: Printed) -> Option<String> {
    let title = rspice_design::drc::DrcViolationType::from_rule_code(row.code)
        .map(|rule| rule.rule().title.to_owned());
    let code = (!printed.code).then(|| match title {
        Some(_) => row.code.to_owned(),
        None => format!("Rule {}", row.code),
    });
    let producer = (!printed.producer).then(|| {
        let name = super::producer_name(row.producer);
        if title.is_none() && code.is_none() {
            format!("{} \u{00b7} {name}", ProblemColumn::Producer.label())
        } else {
            name.into_owned()
        }
    });
    let named = [title, code, producer]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    (!named.is_empty()).then(|| named.join(" \u{00b7} "))
}

/// Where the finding's batch stands, where that is not simply current, and
/// why. "Stale" alone left the reader to guess what to re-run; a current
/// finding is the normal case and says nothing.
///
/// The reason is the producer's own clause and is printed as it stands: the
/// page appending words of its own to it is how a source reason came to read
/// "… since this was reported moved".
fn standing(row: &DiagnosticRow<'_>) -> Option<String> {
    match &row.standing {
        RowStanding::Current => None,
        RowStanding::Stale(reason) => Some(format!("Stale \u{00b7} {reason}")),
        RowStanding::Unavailable(reason) => Some(format!("Cannot be evaluated \u{00b7} {reason}")),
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
            | DiagnosticRoute::AddModelFile
            | DiagnosticRoute::MarkNoConnect { .. }
            | DiagnosticRoute::UpdateSymbolPins { .. }
            | DiagnosticRoute::Stimulus { .. },
        )
        | None => None,
    }
}

/// One related place as words, `route` being how to go there when it can be
/// followed.
///
/// A place in a source document is numbered as its editor numbers it, from
/// one; any other place is numbered from zero and shown from one.
fn related_text(
    related: &rspice_vocabulary::diagnostics::DiagnosticRelatedLocation,
    route: Option<&DiagnosticRoute>,
) -> String {
    let position = match route {
        Some(DiagnosticRoute::CodeDocument { line, .. }) => {
            line.map_or_else(String::new, |line| format!(" \u{00b7} line {line}"))
        }
        _ => related.range.map_or_else(String::new, |range| {
            format!(" \u{00b7} line {}", range.start.line + 1)
        }),
    };
    format!(
        "{}{position} \u{00b7} {}",
        related.document_id, related.message
    )
}

/// The identity of the popup a waiver's reason is typed in.
fn waiver_popup_id() -> egui::Id {
    egui::Id::new("workbench.problems.waiver")
}

/// The popup a waiver's reason is typed in, under the row it waives: the
/// reason, then Cancel and Waive. Enter records it and Escape abandons it,
/// as do the verbs beside it; a press anywhere outside it abandons it too,
/// as a press outside any popup closes it. Waive stays greyed until a reason
/// is typed: a waiver nobody can say why was accepted cannot be audited.
pub(super) fn waiver_popup(
    ui: &Ui,
    row: egui::Rect,
    draft: &mut WaiverDraft,
) -> Option<WaiverStep> {
    // Under the row's first column of text, where the reader's eye already is.
    let anchor = egui::Rect::from_x_y_ranges(
        (row.left() + CONSOLE_BODY_PADDING_X)..=row.right(),
        row.y_range(),
    );
    let mut open = true;
    let mut step = None;
    egui::Popup::new(waiver_popup_id(), ui.ctx().clone(), anchor, ui.layer_id())
        .open_bool(&mut open)
        .align(egui::RectAlign::BOTTOM_START)
        .align_alternatives(&[egui::RectAlign::TOP_START])
        .width(WAIVER_POPUP_WIDTH)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(WAIVER_POPUP_WIDTH);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = CONSOLE_COLUMN_GAP;
                let given = !draft.reason.trim().is_empty();
                // At the control height, as the field beside them is, so the
                // three stand on one line.
                let record = Button::new("Waive")
                    .accent()
                    .enabled(given)
                    .accessible_label("Record the waiver for this reason");
                let cancel = Button::new("Cancel").accessible_label("Abandon this waiver");
                // The field takes what the verbs leave, so the reason is read
                // whole.
                let verbs = record.measured_width(ui)
                    + cancel.measured_width(ui)
                    + 2.0 * ui.spacing().item_spacing.x;
                let response = crate::ui::widgets::text_field(
                    ui,
                    egui::TextEdit::singleline(&mut draft.reason)
                        .id(egui::Id::new("workbench.problems.waiver-reason"))
                        .hint_text("why this finding is accepted")
                        .font(theme::field_mono()),
                    (ui.available_width() - verbs).max(0.0),
                );
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_label("Reason for waiving this finding");
                });
                if std::mem::take(&mut draft.focus) {
                    response.request_focus();
                }
                report_escape_owner(&response);
                if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                    if given {
                        step = Some(WaiverStep::Record);
                    } else {
                        // Nothing to record yet: the reader is still writing.
                        response.request_focus();
                    }
                }
                if cancel.show(ui).clicked() {
                    step = Some(WaiverStep::Cancel);
                }
                if record.show(ui).clicked() {
                    step = Some(WaiverStep::Record);
                }
            });
            if let Some(refusal) = &draft.refusal {
                let _ = crate::ui::widgets::problem_line(ui, Problem::Failure, refusal);
            }
        });
    step.or_else(|| (!open).then_some(WaiverStep::Cancel))
}

#[cfg(test)]
mod tests {
    use super::*;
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

    /// A row that prints all of a finding's names.
    const PRINTED: Printed = Printed {
        code: true,
        producer: true,
    };

    /// A design rule is referred to by its title, which no row prints. Any
    /// rule's code and a finding's producer are said only where the row does
    /// not print them whole.
    #[test]
    fn a_rule_and_a_producer_are_named_only_where_the_row_does_not_print_them() {
        let named = |finding: &DiagnosticRow<'_>, code, producer| {
            rule_reference(finding, Printed { code, producer })
        };
        let mut design = row(None);
        design.code = "DRC-FLOATING-NODE";
        design.producer = "rspice.design.drc";
        let compiler = row(None);
        for (code, producer, by_rule, by_code) in [
            (true, true, "Floating node", None),
            (
                false,
                true,
                "Floating node \u{00b7} DRC-FLOATING-NODE",
                Some("Rule VA-REDECLARED"),
            ),
            (
                true,
                false,
                "Floating node \u{00b7} Design rules",
                Some("Producer \u{00b7} Verilog-A compiler"),
            ),
            (
                false,
                false,
                "Floating node \u{00b7} DRC-FLOATING-NODE \u{00b7} Design rules",
                Some("Rule VA-REDECLARED \u{00b7} Verilog-A compiler"),
            ),
        ] {
            assert_eq!(named(&design, code, producer).as_deref(), Some(by_rule));
            assert_eq!(named(&compiler, code, producer).as_deref(), by_code);
        }
    }

    /// A change the message already asks for, or a rule that asks for what
    /// the advice did, adds nothing; one that says more is said.
    #[test]
    fn a_tooltip_says_nothing_twice() {
        let mut finding = row(None);
        finding.message = "The design changed while it was checked; press Run again";
        finding.details = "Press Run again.";
        assert_eq!(tooltip(&finding, PRINTED, None), finding.message);

        finding.message = "Section ss is not in this file";
        finding.details = "Choose a section the file declares";
        finding.rule = "A section is read by its name. Choose a section the file declares.";
        assert_eq!(
            tooltip(&finding, PRINTED, None),
            "Section ss is not in this file\n\nChoose a section the file declares\n\n\
             A section is read by its name."
        );

        for rule in rspice_design::drc::DrcViolationType::ALL {
            finding.code = rule.rule_code();
            finding.message = "R1 breaks the rule";
            finding.details = rule.suggested_fix();
            finding.rule = rule.rule().explanation;
            let text = tooltip(&finding, PRINTED, None).to_lowercase();
            let mut sentences = std::collections::HashSet::new();
            for sentence in text.split(['.', '\n']).map(str::trim) {
                assert!(
                    sentence.is_empty() || sentences.insert(sentence),
                    "{}: {sentence}",
                    rule.rule_code()
                );
            }
        }
    }

    /// Where a finding about the generated netlist would open is for the
    /// reader who follows it. Why any other finding cannot be followed is
    /// said.
    #[test]
    fn a_netlist_that_was_never_built_is_not_in_the_tooltip() {
        let repair = |remediation| {
            let mut finding = row(Some(DiagnosticRoute::Repair(remediation)));
            finding.message = "Two sources drive this net";
            finding
        };
        let netlist = repair(PreflightRemediation::NetlistSource { line: None });
        assert_eq!(
            tooltip(&netlist, PRINTED, Some("There is no netlist")),
            netlist.message
        );
        let analysis = repair(PreflightRemediation::SimulationPlan { analysis: None });
        assert_eq!(
            tooltip(&analysis, PRINTED, Some("The analysis is gone")),
            "Two sources drive this net\n\nThe analysis is gone"
        );
    }
}
