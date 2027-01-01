//! The commit rule every Simulate form field follows.
//!
//! A text field holds what is typed while it has the keyboard and commits
//! when it lets go of it: Enter, Tab, or a press anywhere else. A select,
//! switch or tick commits at once. Run, Check, Save, and a switch of page,
//! test or workspace first have the field with the keyboard let go of it,
//! and wait for its page to draw that. Text that does not read is never
//! committed: it stays in its field, outlined with the reason. A run or a
//! switch does not start then, and the status line names the field.

use egui::{Id, Response, Stroke, Ui};
use rspice_simulation::test_values::TestValues;
use rspice_simulation_contract::design_variable_quantity::typed_quantity;
use rspice_simulation_contract::field_expressions::{holds_expression, is_typed_expression};

use crate::product::AnalysisInstanceId;
use crate::quantity::{
    QuantityPresentationPolicy, StatedUnit, UiNumberLocale, format_engineering_value,
    parse_engineering_value,
};
use crate::simulation::plan::{AnalysisDraft, NumericOverrideOption};
use crate::state::SimulationPage;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::{DraftEdit, OpenDraft, OpenField, Workspace};

use super::advanced_options::{self, OptionEdit};

/// Where a form keeps, for the frame it draws in, the field that has the
/// keyboard.
fn mark_slot() -> Id {
    Id::new("rspice.simulate.open-field")
}

/// Where a form tells its open field, for the frame it draws in, what to do.
fn cue_slot() -> Id {
    Id::new("rspice.simulate.field-cue")
}

/// What the open field does in the frame its form draws.
#[derive(Clone, Default)]
struct FieldCue {
    id: Option<Id>,
    refocus: bool,
    refusal: Option<String>,
}

/// Where a form keeps, for the frame it draws in, the refusals it states
/// under its fields.
fn refusals_slot() -> Id {
    Id::new("rspice.simulate.field-refusals")
}

/// The refusals a form states under its fields, by the label each field is
/// drawn under; which of them a field stated this frame; the field a
/// followed finding is about, to be put in view with the keyboard in it; and
/// the rows that stand for a field under a label of their own, as (row,
/// field).
#[derive(Clone, Default)]
struct FieldRefusals {
    reasons: Vec<(String, String)>,
    stated: Vec<String>,
    focus: Option<String>,
    renamed: Vec<(String, String)>,
}

/// Before a form draws, after [`begin_form`]: the refusals to state under
/// its fields, by label, and the field to put in view and give the
/// keyboard.
pub(super) fn refuse_fields(ui: &Ui, reasons: Vec<(String, String)>, focus: Option<String>) {
    ui.data_mut(|data| {
        data.insert_temp(
            refusals_slot(),
            FieldRefusals {
                reasons,
                focus,
                ..FieldRefusals::default()
            },
        );
    });
}

/// After a form drew: the labels whose field stated its refusal.
pub(super) fn end_refusals(ui: &Ui) -> Vec<String> {
    let Some(mut refusals) = ui.data_mut(|data| data.remove_temp::<FieldRefusals>(refusals_slot()))
    else {
        return Vec::new();
    };
    for (row, field) in refusals.renamed {
        if refusals.stated.contains(&row) {
            refusals.stated.push(field);
        }
    }
    refusals.stated
}

/// Before a row labelled `row` draws: it holds what a refusal calls `field`,
/// whose label follows what the form's other rows choose, so it states that
/// field's refusal and takes its focus.
pub(super) fn stand_for(ui: &Ui, row: &str, field: &str) {
    if row == field {
        return;
    }
    ui.data_mut(|data| {
        let Some(mut refusals) = data.get_temp::<FieldRefusals>(refusals_slot()) else {
            return;
        };
        for (label, _) in &mut refusals.reasons {
            if label == field {
                row.clone_into(label);
            }
        }
        if refusals.focus.as_deref() == Some(field) {
            refusals.focus = Some(row.to_owned());
        }
        refusals.renamed.push((row.to_owned(), field.to_owned()));
        data.insert_temp(refusals_slot(), refusals);
    });
}

/// The refusal of the field labelled `label`, while a form that states
/// them under its fields draws.
fn field_refusal(ui: &Ui, label: &str) -> Option<String> {
    ui.data(|data| data.get_temp::<FieldRefusals>(refusals_slot()))
        .and_then(|refusals| {
            refusals
                .reasons
                .iter()
                .find(|(field, _)| field == label)
                .map(|(_, reason)| reason.clone())
        })
}

/// The refusal the row labelled `label` states under itself: once a frame,
/// however many times a row of that label draws.
pub(crate) fn take_field_refusal(ui: &Ui, label: &str) -> Option<String> {
    let reason = field_refusal(ui, label)?;
    ui.data_mut(|data| {
        let mut refusals = data.get_temp::<FieldRefusals>(refusals_slot())?;
        if refusals.stated.iter().any(|stated| stated == label) {
            return None;
        }
        refusals.stated.push(label.to_owned());
        data.insert_temp(refusals_slot(), refusals);
        Some(reason)
    })
}

/// Whether the field labelled `label` is the one a followed finding is
/// about: true once, for the field that takes it.
pub(crate) fn take_focus(ui: &Ui, label: &str) -> bool {
    ui.data_mut(|data| {
        let Some(mut refusals) = data.get_temp::<FieldRefusals>(refusals_slot()) else {
            return false;
        };
        if refusals.focus.as_deref() != Some(label) {
            return false;
        }
        refusals.focus = None;
        data.insert_temp(refusals_slot(), refusals);
        true
    })
}

/// `reason` as the line under the field labelled `label` says it: the
/// field's name dropped where the sentence opens with it, since the field
/// stands right above, as "Must be a whole number…" under From harmonic.
pub(crate) fn under_field(label: &str, reason: &str) -> String {
    let mut rest = reason.trim();
    while let Some(after) = rest
        .get(..label.len())
        .filter(|head| head.eq_ignore_ascii_case(label))
        .map(|_| &rest[label.len()..])
    {
        let next = if let Some(detail) = after.strip_prefix(':') {
            detail.trim_start()
        } else if let Some(spaced) = after.strip_prefix(' ')
            && PREDICATES.iter().any(|verb| spaced.starts_with(verb))
        {
            spaced
        } else {
            break;
        };
        if next.is_empty() {
            break;
        }
        rest = next;
    }
    capitalised(rest)
}

/// How what is said of a field goes on after the field's name.
const PREDICATES: [&str; 6] = ["must ", "is ", "needs ", "cannot ", "has ", "does "];

/// `reason` with the end the lines under a form's fields have: a full stop
/// after a sentence, and none after what is only a part of one, as "Must be
/// above 0" and "No net vref in amp" are.
pub(crate) fn closed(reason: &str) -> String {
    let line = reason.trim_end();
    let opening = line.to_lowercase();
    let part = !line.contains(". ")
        && (opening.starts_with("no ") || PREDICATES.iter().any(|verb| opening.starts_with(verb)));
    let words = line.trim_end_matches('.');
    if part {
        words.to_owned()
    } else {
        format!("{words}.")
    }
}

/// `text` opening with a capital letter, as a sentence that stands on its
/// own does.
pub(crate) fn capitalised(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// A text field drawn by `draw`, under the commit rule. `label` is what its
/// row states, and what a refusal names it by.
pub(crate) fn text_field(
    ui: &mut Ui,
    label: &str,
    draw: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let mut response = draw(ui);
    let cue = ui
        .data(|data| data.get_temp::<FieldCue>(cue_slot()))
        .filter(|cue| cue.id == Some(response.id));
    let mut cue_refused = false;
    if let Some(cue) = cue {
        if cue.refocus {
            response.request_focus();
        }
        if let Some(reason) = cue.refusal {
            cue_refused = true;
            let t = Tokens::get(ui.ctx());
            ui.painter().rect_stroke(
                response.rect,
                t.radius,
                Stroke::new(1.0, t.color.err),
                egui::StrokeKind::Inside,
            );
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_description(reason.clone());
                node.set_invalid(egui::accesskit::Invalid::True);
            });
            response = response.on_hover_text(reason);
        }
    }
    // A refusal the form states under this field outlines it too, and says
    // the reason to a screen reader on the field itself, unless the text the
    // field holds was just refused and says so already.
    if !cue_refused && let Some(reason) = field_refusal(ui, label) {
        let t = Tokens::get(ui.ctx());
        ui.painter().rect_stroke(
            response.rect,
            t.radius,
            Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description(reason);
            node.set_invalid(egui::accesskit::Invalid::True);
        });
    }
    // The field a followed finding is about comes into view with the
    // keyboard in it.
    if take_focus(ui, label) {
        response.request_focus();
        response.scroll_to_me(Some(egui::Align::Center));
    }
    if response.has_focus() {
        let open = OpenField {
            id: response.id,
            label: label.to_owned(),
        };
        ui.data_mut(|data| data.insert_temp(mark_slot(), open));
    }
    response
}

/// Where a form keeps how its reader writes numbers, and the text of the
/// field being typed in.
fn typed_slot() -> Id {
    Id::new("rspice.simulate.typed-value")
}

/// Where a row leaves the unit of the value field it is about to draw.
fn unit_slot() -> Id {
    Id::new("rspice.simulate.typed-unit")
}

/// Where the form of an analysis leaves what the expressions in its fields
/// are worth: only its fields take expressions of the test's variables.
fn expressions_slot() -> Id {
    Id::new("rspice.simulate.takes-expressions")
}

/// What the expressions in the fields of the form that draws are worth.
#[derive(Clone)]
struct ExpressionValues {
    values: std::sync::Arc<TestValues>,
    /// The test's own temperature.
    celsius: f64,
    /// How many significant digits the reader has numbers shown with.
    digits: usize,
}

impl ExpressionValues {
    /// What `text`, held by a field of `unit`, is worth, as its reader writes
    /// numbers, where it holds an expression and every number in it reads.
    fn result(&self, text: &str, unit: &str) -> Option<String> {
        if !holds_expression(text) {
            return None;
        }
        let worked_out = self.values.work_out_text(text, self.celsius).ok()?;
        let numbers = worked_out
            .split(',')
            .map(|entry| parse_engineering_value(entry.trim()).ok())
            .collect::<Option<Vec<_>>>()?;
        Some(match numbers.as_slice() {
            [number] => rspice_results::number_format::fmt_reading(*number, unit, self.digits),
            numbers => numbers
                .iter()
                .map(|number| format_engineering_value(*number))
                .collect::<Vec<_>>()
                .join(", "),
        })
    }
}

/// State what the expression in the field `response` drew is worth, muted at
/// the field's right end behind its `text`. Where the two do not both fit,
/// the pointer over the field shows it.
fn state_result(ui: &Ui, response: Response, text: &str, unit: &str) -> Response {
    let Some(result) = ui
        .data(|data| data.get_temp::<ExpressionValues>(expressions_slot()))
        .and_then(|values| values.result(text, unit))
    else {
        return response;
    };
    let result = format!("= {result}");
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_description(result.clone());
    });
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter();
    let typed = painter.layout_no_wrap(text.to_owned(), theme::field_mono(), t.color.text);
    let stated = painter.layout_no_wrap(
        result.clone(),
        theme::mono(tokens::FS_0, FontWeight::Regular),
        t.color.text_dim,
    );
    let needed = typed.size().x + stated.size().x + 2.0 * tokens::FIELD_TEXT_INSET;
    if needed + tokens::FORM_ROW_GAP > response.rect.width() {
        return response.on_hover_text(result);
    }
    let at = egui::pos2(
        response.rect.right() - tokens::FIELD_TEXT_INSET - stated.size().x,
        response.rect.center().y - stated.size().y * 0.5,
    );
    painter.galley(at, stated, t.color.text_dim);
    response
}

/// What an analysis's field of `unit` is to hold for the typed `text`, as
/// [`super::analysis_form::read_typed_quantity`] says it, or the expression
/// it is, which the analysis takes where a number goes.
pub(super) fn read_number_or_expression(
    text: &str,
    unit: StatedUnit<'static>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<Option<String>, String> {
    let read = super::analysis_form::read_typed_quantity(text, unit, policy, locale);
    if read.is_ok() {
        return read;
    }
    let Ok(spelled) = unit.deck_text(text, policy, locale) else {
        return read;
    };
    if is_typed_expression(&spelled)? {
        Ok(Some(spelled))
    } else {
        read
    }
}

/// What is being typed in one value field, and what its draft holds for it,
/// as the deck spells it.
#[derive(Clone)]
struct TypedValue {
    field: Id,
    text: String,
    held: String,
}

/// What a row says of the value field it is about to draw. A row that says
/// nothing draws a number, or an expression, that states no unit.
#[derive(Clone, Copy)]
enum Expected {
    /// A number of this unit.
    Number(
        StatedUnit<'static>,
        QuantityPresentationPolicy,
        UiNumberLocale,
    ),
    /// Words, or numbers with commas between them, where no comma is a
    /// decimal mark.
    List,
}

/// Note how the reader writes numbers, for the value fields drawn after it.
pub(crate) fn note_spelling(ui: &Ui, policy: QuantityPresentationPolicy, locale: UiNumberLocale) {
    ui.data_mut(|data| data.insert_temp(typed_slot(), (policy, locale)));
}

/// State the unit of the value field drawn next: what is typed in it is read
/// as a number of that unit.
pub(super) fn expect_unit(
    ui: &Ui,
    unit: StatedUnit<'static>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let expected = Expected::Number(unit, policy, locale);
    ui.data_mut(|data| data.insert_temp(unit_slot(), Some(expected)));
}

/// State that the value field drawn next takes words or a list of numbers.
pub(super) fn expect_list(ui: &Ui) {
    ui.data_mut(|data| data.insert_temp(unit_slot(), Some(Expected::List)));
}

/// Draw a field for a value over `value`, the text the deck is generated
/// from, in the row labelled `label`. The field shows what is typed, `10M` or
/// `10 kΩ`, for as long as it has the keyboard, while `value` always holds
/// what the deck is to read, `10Meg` or `10k`: a run started with the field
/// still open reads the same number. Text that does not read stays as it was
/// typed, and is refused with the reason once the field lets go.
pub(crate) fn value_text(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    draw: impl FnOnce(&mut Ui, &mut String) -> Response,
) -> Response {
    let field = ui.next_auto_id();
    let expected = ui
        .data_mut(|data| data.remove_temp::<Option<Expected>>(unit_slot()))
        .flatten();
    let mut text = ui
        .data(|data| data.get_temp::<TypedValue>(typed_slot()))
        .filter(|typed| typed.field == field && typed.held == *value)
        .map_or_else(|| value.clone(), |typed| typed.text);
    let shown = text.clone();
    let response = draw(ui, &mut text);
    if text != shown {
        let (policy, locale): (QuantityPresentationPolicy, UiNumberLocale) = ui
            .data(|data| data.get_temp(typed_slot()))
            .unwrap_or_default();
        let read = match expected {
            Some(Expected::Number(unit, policy, locale)) => {
                let takes_expressions = ui
                    .data(|data| data.get_temp::<ExpressionValues>(expressions_slot()))
                    .is_some();
                if takes_expressions {
                    read_number_or_expression(&text, unit, policy, locale)
                } else {
                    super::analysis_form::read_typed_quantity(&text, unit, policy, locale)
                }
            }
            Some(Expected::List) => Ok(Some(policy.deck_spelling(&text))),
            None => match StatedUnit::of("").deck_text(&text, policy, locale) {
                Ok(spelled) => Ok(Some(spelled)),
                Err(error) if error.asks_for_another_spelling() => Err(error.to_string()),
                Err(_) => Ok(None),
            },
        };
        note_reading(&response, label, read.as_ref().err().cloned());
        *value = match read {
            // Blanks at the ends stay, as the deck reads past them.
            Ok(Some(spelled)) if spelled != text.trim() => spelled,
            _ => text.clone(),
        };
    }
    if response.has_focus() {
        let typed = TypedValue {
            field,
            text,
            held: value.clone(),
        };
        ui.data_mut(|data| data.insert_temp(typed_slot(), typed));
    } else if response.lost_focus() {
        ui.data_mut(|data| data.remove::<TypedValue>(typed_slot()));
    }
    let unit = match expected {
        Some(Expected::Number(unit, ..)) => unit.unit(),
        Some(Expected::List) | None => "",
    };
    state_result(ui, response, value, unit)
}

/// Where a form keeps, while a field of it holds text it did not commit, the
/// fields whose text does not read and why.
fn readings_slot() -> Id {
    Id::new("rspice.simulate.unread-fields")
}

/// Note what the quantity field of the row labelled `label` reads as it is
/// typed in: `refusal`, the reason its text does not read, or that it does.
fn note_reading(response: &Response, label: &str, refusal: Option<String>) {
    response.ctx.data_mut(|data| {
        let unread = data.get_temp_mut_or_default::<Vec<(OpenField, String)>>(readings_slot());
        unread.retain(|(field, _)| field.id != response.id);
        unread.extend(refusal.map(|reason| {
            let stop = if reason.ends_with('.') { "" } else { "." };
            let field = OpenField {
                id: response.id,
                label: label.to_owned(),
            };
            (field, format!("{reason}{stop}"))
        }));
    });
}

/// The fields of the form whose text does not read, each with its own reason,
/// the one typed in first in front.
pub(super) fn unread_fields(ui: &Ui) -> Vec<(OpenField, String)> {
    ui.data(|data| data.get_temp(readings_slot()))
        .unwrap_or_default()
}

/// Why what `field` holds does not read, if it does not.
pub(super) fn unread_text(ui: &Ui, field: Id) -> Option<String> {
    let mut unread = unread_fields(ui).into_iter();
    unread
        .find(|(unread, _)| unread.id == field)
        .map(|(_, reason)| reason)
}

/// Before the form of an analysis of `model`'s open test draws: tell
/// `open`'s field what to do this frame, forget which field had the keyboard
/// last frame, and note how the reader writes numbers and what the
/// expressions in the form's fields are worth.
pub(super) fn begin_form(
    ui: &Ui,
    open: Option<&mut OpenDraft>,
    model: &Model,
    locale: UiNumberLocale,
) {
    if open.is_none() {
        // Every field shows what the test holds.
        ui.data_mut(|data| data.remove::<Vec<(OpenField, String)>>(readings_slot()));
    }
    let cue = open.map_or_else(FieldCue::default, |open| FieldCue {
        id: Some(open.field.id),
        refocus: std::mem::take(&mut open.refocus),
        refusal: open.refusal.clone(),
    });
    note_spelling(ui, model.preferences.quantity_presentation_policy(), locale);
    let values = ExpressionValues {
        values: model.field_values(),
        celsius: model.sim_setup.reference_pvt.temperature_celsius,
        digits: super::page_variables::significant_digits(model),
    };
    ui.data_mut(|data| {
        data.insert_temp(expressions_slot(), values);
        data.insert_temp(cue_slot(), cue);
        data.remove::<OpenField>(mark_slot());
    });
}

/// After a form drew: the field that has the keyboard, if one does.
pub(super) fn end_form(ui: &Ui) -> Option<OpenField> {
    ui.data_mut(|data| {
        data.remove::<FieldCue>(cue_slot());
        data.remove::<ExpressionValues>(expressions_slot());
        let open = data.get_temp::<OpenField>(mark_slot());
        data.remove::<OpenField>(mark_slot());
        open
    })
}

/// Where a field stands, as the notice sends the reader to it, and why
/// its text was refused.
struct Refused {
    place: String,
    reason: String,
}

impl Refused {
    /// A field of Simulate's `page`.
    fn on(page: SimulationPage) -> impl FnOnce(String) -> Self {
        move |reason| Self {
            place: format!("on the {} page of Simulate", page.label()),
            reason,
        }
    }

    fn at(place: &str) -> impl FnOnce(String) -> Self {
        move |reason| Self {
            place: place.to_owned(),
            reason,
        }
    }
}

/// Commit whatever field is open, before something that reads what it
/// holds starts, or another page takes its place. A field whose text does
/// not read keeps it, takes the keyboard back and is named in the error. The
/// status line says each time which field it is and where it stands.
pub fn commit_open_drafts(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    commit_open(cx).map_err(|refused| state(cx, refused))
}

/// [`commit_open_drafts`], before a run, a check or a save reads what every
/// field holds: one refused earlier that still shows what was typed is in
/// none of them, so it is named too, whichever page it stands on.
pub fn commit_every_field(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    commit_open(cx)
        .and_then(|()| refused_earlier(cx).map_or(Ok(()), Err))
        .map_err(|refused| state(cx, refused))
}

/// Say in a notice which field was refused, why, and where it stands.
fn state(cx: &mut Cx<'_, SimulateFeature>, refused: Refused) -> String {
    cx.wb.prompt_refused_field(&refused.reason, &refused.place);
    refused.reason
}

fn commit_open(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), Refused> {
    const SETUP_PANEL: &str = "in the Setup panel of Design";
    super::page_variables::commit_open_cell(cx).map_err(Refused::on(SimulationPage::Variables))?;
    super::page_outputs::commit_open_cell(cx).map_err(Refused::on(SimulationPage::Outputs))?;
    super::page_solver::commit_open_field(cx).map_err(Refused::on(SimulationPage::Solver))?;
    crate::workbench::docks::setup_panel::commit_open_cell(cx).map_err(Refused::at(SETUP_PANEL))?;
    let in_setup_panel = cx.wb.workspace == Workspace::Design;
    commit_form_field(cx).map_err(|reason| {
        if in_setup_panel {
            Refused::at(SETUP_PANEL)(reason)
        } else {
            Refused::on(SimulationPage::Analyses)(reason)
        }
    })
}

/// A field or cell that has let go, was refused and still shows what was
/// typed in it.
fn refused_earlier(cx: &Cx<'_, SimulateFeature>) -> Option<Refused> {
    super::page_outputs::refused_field(&cx.state.outputs)
        .map(Refused::on(SimulationPage::Outputs))
        .or_else(|| {
            super::page_solver::refused_field(&cx.state.options)
                .map(Refused::on(SimulationPage::Solver))
        })
        .or_else(|| {
            super::page_runset::refused_field(&cx.state.run_set)
                .map(|(page, reason)| Refused::on(page)(reason))
        })
        .or_else(|| {
            super::page_connect_rules::refused_field(&cx.state.connect_rules)
                .map(Refused::on(SimulationPage::ConnectRules))
        })
        .or_else(|| {
            cx.state
                .wave_files
                .refused_field(|analysis| committed_draft(cx.model, analysis).is_some())
                .map(Refused::on(SimulationPage::Analyses))
        })
        .or_else(|| {
            cx.state
                .verification
                .checks_soa_draft
                .as_ref()
                .and_then(|draft| draft.refusal.clone())
                .map(Refused::at("on the Checks page of Verify"))
        })
        .or_else(|| {
            crate::workbench::docks::inspector::verify::refused_field(cx.model, cx.state)
                .map(Refused::at("in Verify\u{2019}s inspector"))
        })
}

/// Commit the open field of an analysis's form.
fn commit_form_field(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    let Some(open) = cx.state.open_draft.take() else {
        return Ok(());
    };
    if committed_draft(cx.model, open.edit.instance()).is_none() {
        // Its analysis is gone, and with it the field: nothing is left to
        // commit it into.
        return Ok(());
    }
    if let Some(reason) = open.refusal.clone() {
        return refuse(cx, open, reason);
    }
    if let Some(reason) = open.unread.clone() {
        let reason = field_reason(&open.field.label, &reason);
        return refuse(cx, open, reason);
    }
    let outcome = match &open.edit {
        DraftEdit::Analysis { instance, draft } => {
            commit_analysis(cx, *instance, draft, &open.field.label)
        }
        DraftEdit::AnalysisOption {
            instance,
            option,
            text,
        } => commit_option(cx, *instance, *option, text),
    };
    match outcome {
        Ok(()) => Ok(()),
        Err(reason) => {
            let reason = field_reason(&open.field.label, &reason);
            refuse(cx, open, reason)
        }
    }
}

/// Keep `open` with `reason` and give it the keyboard back.
fn refuse(
    cx: &mut Cx<'_, SimulateFeature>,
    mut open: OpenDraft,
    reason: String,
) -> Result<(), String> {
    open.refusal = Some(reason.clone());
    open.refocus = true;
    cx.state.open_draft = Some(open);
    Err(reason)
}

/// `text`, which was typed and refused, and why.
pub(crate) fn not_taken(text: &str, reason: &str) -> String {
    format!("\u{201c}{}\u{201d} was not taken: {reason}", text.trim())
}

/// `reason` as the refusal of the field labelled `label`: the field's name,
/// then what is wrong, once.
pub(super) fn field_reason(label: &str, reason: &str) -> String {
    let detail = reason
        .split_once(':')
        .filter(|(named, _)| named.trim().eq_ignore_ascii_case(label))
        .map_or(reason, |(_, detail)| detail)
        .trim();
    format!("{label}: {detail}")
}

/// Commit an analysis's fields as its form holds them, after the field
/// labelled `field` was typed in. Refused, with the reason, when that field
/// holds a problem.
pub(super) fn commit_analysis(
    cx: &mut Cx<'_, SimulateFeature>,
    instance: AnalysisInstanceId,
    working: &AnalysisDraft,
    field: &str,
) -> Result<(), String> {
    let Some(committed) = committed_draft(cx.model, instance) else {
        return Ok(());
    };
    if same_draft(working, &committed) {
        return Ok(());
    }
    if let Some(problem) = new_problem(
        cx.model,
        &mut cx.state.periodic_sources,
        working,
        &committed,
        field,
    ) {
        return Err(problem);
    }
    super::commit_draft(cx, instance, working.clone(), Some(field));
    Ok(())
}

/// The fields of `instance` as the plan holds them.
pub(super) fn committed_draft(
    model: &Model,
    instance: AnalysisInstanceId,
) -> Option<AnalysisDraft> {
    model
        .sim_setup
        .stable_analysis_plan()
        .ok()?
        .instance(instance)
        .map(|target| target.draft().clone())
}

/// Whether two drafts hold the same values.
pub(super) fn same_draft(left: &AnalysisDraft, right: &AnalysisDraft) -> bool {
    match (serde_json::to_vec(left), serde_json::to_vec(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// The problem an edit of the field labelled `field` brought, which turned
/// `committed` into `working`. A problem of another field is not the edit's:
/// an analysis is filled in one field at a time, and until its last one it
/// is unfinished, which its form and its row say. A problem of the settings
/// together, which names no field, is the edit's where there was none before.
/// What the circuit's sources refuse is asked of the design as it stands,
/// waited for where `sources` is still reading it.
///
/// A name the test gives no value yet is no problem of the edit's: the field
/// takes it, as a part's value does, and the form, the list and the check say
/// it has none.
pub(super) fn new_problem(
    model: &Model,
    sources: &mut super::PeriodicSources,
    working: &AnalysisDraft,
    committed: &AnalysisDraft,
    field: &str,
) -> Option<String> {
    let reads_sources =
        |draft: &AnalysisDraft| matches!(draft, AnalysisDraft::Envelope(_) | AnalysisDraft::Pss(_));
    let sources =
        (reads_sources(working) || reads_sources(committed)).then(|| sources.settled(model));
    let problems = |draft: &AnalysisDraft| {
        super::analysis_refusals(
            model,
            draft,
            sources.as_deref().filter(|_| reads_sources(draft)),
        )
    };
    let before = problems(committed);
    problems(working)
        .into_iter()
        .filter(|problem| !before.contains(problem))
        .filter(|problem| !TestValues::is_refusal(&problem.reason))
        .find(|problem| match problem.field {
            Some(at) => at == field,
            None => before.is_empty(),
        })
        .map(|problem| problem.reason)
}

/// Commit one option field of `instance` holding `text`. Refused, with the
/// reason, when the option does not take it.
pub(super) fn commit_option(
    cx: &mut Cx<'_, SimulateFeature>,
    instance: AnalysisInstanceId,
    option: NumericOverrideOption,
    text: &str,
) -> Result<(), String> {
    let Some(draft) = committed_draft(cx.model, instance) else {
        return Ok(());
    };
    let policy = cx.model.preferences.quantity_presentation_policy();
    let read = |typed: &str| {
        typed_quantity(
            typed,
            StatedUnit::of(option.unit()),
            policy,
            cx.wb.number_locale,
        )
    };
    // A comma stands between two times of a list, whatever the decimal mark.
    let text = if option == NumericOverrideOption::OutputTimePoints {
        text.split([',', ';', '\n'])
            .map(read)
            .collect::<Result<Vec<_>, _>>()?
            .join(", ")
    } else {
        read(text)?
    };
    let edit = super::analysis_form::options::offered(cx.model, &draft, instance)
        .iter()
        .flat_map(|section| &section.rows)
        .find(|row| row.option == option)
        .and_then(|row| advanced_options::well_edit(row, &text));
    match edit {
        Some(edit) => commit_option_edit(cx, instance, &edit),
        None => Ok(()),
    }
}

/// Write one option edit to the plan: a value, or the option returned to
/// the plan's own. The writer states a refusal itself; the reason comes back
/// so the field can keep its text and say it.
fn commit_option_edit(
    cx: &mut Cx<'_, SimulateFeature>,
    instance: AnalysisInstanceId,
    edit: &OptionEdit,
) -> Result<(), String> {
    match edit {
        OptionEdit::Set(option, authored) => {
            super::page_solver::write_numeric_record(cx, instance, *option, authored.trim())
        }
        OptionEdit::Clear(option) => {
            let cleared = cx
                .model
                .sim_setup
                .stable_analysis_plan()
                .ok()
                .and_then(|plan| plan.instance(instance))
                .and_then(|target| target.numeric_override().cloned())
                .map(|mut record| {
                    record.clear(*option);
                    record
                });
            match cleared {
                Some(record) => {
                    super::lifecycle::commit_numeric_override(cx, instance, Some(record))
                }
                None => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
    use crate::workbench::simulate::test_host::SimulateTestHost;
    use rspice_simulation_contract::drafts::NoiseDraft;

    #[test]
    fn a_refusal_names_its_field_once() {
        assert_eq!(
            field_reason(
                "Stop time",
                "stop time: '1q' ends in 'q', which is not a unit; use f, p, n, u, m, k, meg, g or t."
            ),
            "Stop time: '1q' ends in 'q', which is not a unit; use f, p, n, u, m, k, meg, g or t."
        );
        assert_eq!(
            field_reason("Reltol", "enter a value."),
            "Reltol: enter a value."
        );
    }

    /// The line under a field does not name the field it stands under, and
    /// leaves a sentence that opens with another field's name alone.
    #[test]
    fn a_refusal_under_its_field_drops_the_fields_name() {
        assert_eq!(
            under_field(
                "From harmonic",
                "From harmonic must be a whole number of fundamentals, 0 or more, not '1.5'"
            ),
            "Must be a whole number of fundamentals, 0 or more, not '1.5'"
        );
        assert_eq!(
            under_field(
                "From harmonic",
                "From harmonic: From harmonic must be 0 or more"
            ),
            "Must be 0 or more"
        );
        assert_eq!(
            under_field("Stop time", "stop time: enter a value."),
            "Enter a value."
        );
        assert_eq!(
            under_field("Start", "start frequency: enter a value."),
            "Start frequency: enter a value."
        );
        assert_eq!(
            under_field("Stop", "Stop must not be below Start"),
            "Must not be below Start"
        );
    }

    /// A line under a field ends with a full stop where it is a sentence,
    /// whether its reason was written with one or not.
    #[test]
    fn the_lines_under_fields_end_alike() {
        for (reason, line) in [
            ("Must be above 0", "Must be above 0"),
            ("Must be above 0.", "Must be above 0"),
            ("No net vref in amp", "No net vref in amp"),
            ("Enter a value.", "Enter a value."),
            (
                "Start time must be below Stop time",
                "Start time must be below Stop time.",
            ),
            (
                "Is set by a later rule. Remove one of the two.",
                "Is set by a later rule. Remove one of the two.",
            ),
        ] {
            assert_eq!(closed(reason), line);
        }
    }

    /// An analysis is filled in one field at a time: what its other fields
    /// still need keeps none of them from taking what was typed in it.
    #[test]
    fn a_field_is_kept_while_another_is_still_empty() {
        type Fill = fn(&mut AnalysisDraft);
        let fills: [(AnalysisKind, &str, Fill); 4] = [
            (AnalysisKind::Noise, "Output", |draft| {
                if let AnalysisDraft::Noise(noise) = draft {
                    noise.output = "out".to_owned();
                }
            }),
            (AnalysisKind::Noise, "Input source", |draft| {
                if let AnalysisDraft::Noise(noise) = draft {
                    noise.input = "V1".to_owned();
                }
            }),
            (AnalysisKind::TransferFunction, "Input source", |draft| {
                if let AnalysisDraft::TransferFunction(xf) = draft {
                    xf.input_source = "V1".to_owned();
                }
            }),
            (
                AnalysisKind::TransferFunction,
                "Output expression",
                |draft| {
                    if let AnalysisDraft::TransferFunction(xf) = draft {
                        xf.output_expression = "V(out)".to_owned();
                    }
                },
            ),
        ];
        let model = SimulateTestHost::default().model;
        for (kind, field, fill) in fills {
            let empty = AnalysisDraft::for_kind(kind);
            let mut filled = empty.clone();
            fill(&mut filled);
            assert!(!super::same_draft(&filled, &empty));

            assert_eq!(
                new_problem(&model, &mut Default::default(), &filled, &empty, field),
                None,
                "{kind:?}: {field}"
            );
        }
    }

    /// A row whose label follows another row's choice states the refusal of
    /// the field it stands for, takes its focus, and counts as its row.
    #[test]
    fn a_row_under_another_label_states_its_fields_refusal() {
        use rspice_ui_kit::raster::HeadlessContext as _;

        let ctx = egui::Context::default();
        let mut stated = None;
        let mut drawn = Vec::new();
        let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let refused = ("Source".to_owned(), "choose what to step".to_owned());
                refuse_fields(ui, vec![refused], Some("Source".to_owned()));
                stand_for(ui, "Variable", "Source");
                assert!(take_focus(ui, "Variable"));
                stated = take_field_refusal(ui, "Variable");
                drawn = end_refusals(ui);
            });
        });
        assert_eq!(stated.as_deref(), Some("choose what to step"));
        assert_eq!(drawn, ["Variable", "Source"]);
    }

    /// A sweep that ends below its start is refused in the field that says
    /// where it ends, and is that field's to put right when the other one
    /// moved.
    #[test]
    fn a_field_is_refused_for_its_own_problem_alone() {
        let model = SimulateTestHost::default().model;
        let sweep = |start: &str, stop: &str| {
            AnalysisDraft::Noise(NoiseDraft {
                output: "out".to_owned(),
                input: "V1".to_owned(),
                fstart: start.to_owned(),
                fstop: stop.to_owned(),
                ..NoiseDraft::default()
            })
        };
        let committed = sweep("1k", "1meg");
        assert_eq!(
            new_problem(
                &model,
                &mut Default::default(),
                &sweep("1k", "10"),
                &committed,
                "Stop"
            )
            .as_deref(),
            Some("noise stop frequency must be at least the start frequency")
        );
        assert_eq!(
            new_problem(
                &model,
                &mut Default::default(),
                &sweep("10meg", "1meg"),
                &committed,
                "Start"
            ),
            None
        );
    }
}
