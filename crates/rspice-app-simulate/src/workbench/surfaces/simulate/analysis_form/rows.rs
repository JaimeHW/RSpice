//! The rows every analysis form is built from: label-left field rows, input,
//! quantity, choice and switch rows, section bands, notes and action lines.

use super::*;
use rspice_ui_kit::widgets::control_height;

const XF_ENABLED_CHOICES: &[&str] = &["Enabled", "Disabled"];

/// The room a number or a short value needs: a quantity, a count, a
/// tolerance, a word such as `auto`. Half the form's value column.
pub(crate) const VALUE_WELL_WIDTH: f32 = 140.0;

/// The width of the form's value column, which every well and chooser of a
/// form spans: two value wells and the gap between them, room for a name, an
/// expression or a list.
pub(crate) const NAME_WELL_WIDTH: f32 = 2.0 * VALUE_WELL_WIDTH + tokens::FORM_ROW_GAP;

/// The memory key under which a form's wells are asked to fill their rows.
const WELLS_FILL: &str = "workbench.simulate.form.wells-fill";

/// Draw `add` with every well starting `value_left` in from its row's left
/// edge and reaching the row's right edge, rather than standing at the page's
/// widths: for a form in a dock, as narrow as Design's Setup tab, whose wells
/// stand on the rule of the tables' second column and end where the tables
/// end.
pub(crate) fn filling_wells<R>(ui: &mut Ui, value_left: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let id = egui::Id::new(WELLS_FILL);
    ui.data_mut(|data| data.insert_temp(id, value_left));
    let inner = rspice_ui_kit::panels::value_column_at(ui, value_left, add);
    ui.data_mut(|data| data.remove::<f32>(id));
    inner
}

/// Where the form being drawn asked its wells to start, when it asked them
/// to fill their rows.
fn wells_from(ui: &Ui) -> Option<f32> {
    ui.data(|data| data.get_temp::<f32>(egui::Id::new(WELLS_FILL)))
}

/// Whether the form being drawn asked its wells to fill their rows.
fn wells_fill(ui: &Ui) -> bool {
    wells_from(ui).is_some()
}

/// Where a row `width` wide starts its label and its value, from its left
/// edge: on the kit's property columns, or where a form filling its wells
/// asked them to start.
fn control_columns(ui: &Ui, width: f32) -> (f32, f32) {
    let (label_left, value_left) = property_row_control_columns(ui, width);
    (label_left, wells_from(ui).unwrap_or(value_left))
}

/// How wide a value's well stands in the row `ui` lays out: the form's one
/// value column, as wide as a name's, so every control of a form ends on the
/// same right edge.
pub(crate) fn value_width(ui: &Ui) -> f32 {
    name_width(ui)
}

/// How wide a name's well stands in the row `ui` lays out.
pub(crate) fn name_width(ui: &Ui) -> f32 {
    if wells_fill(ui) {
        return ui.available_width();
    }
    NAME_WELL_WIDTH.min(ui.available_width())
}

/// How wide a chooser stands: the form's one value column, whatever its
/// choices, so a form's choosers and wells end on the same right edge.
pub(crate) fn choice_width(ui: &Ui) -> f32 {
    name_width(ui)
}

/// One field of a form: the kit's property row, its label in the label
/// column, its control in the value column at the row's field height, so the
/// form's rows keep the panel's rhythm and stand a form gap apart. `helper`
/// is a word or two the label cannot carry (the notation, where an empty
/// value comes from); hovering the row shows it. The control is a name's
/// well wide at most: no field stretches across the editor.
pub(in crate::workbench::surfaces::simulate) fn field_cell<R>(
    ui: &mut Ui,
    label: &str,
    helper: Option<&str>,
    add_control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let mut inner = None;
    let row = ui
        .scope(|ui| {
            inner = Some(property_row_control(ui, label, |ui| {
                ui.set_width(name_width(ui));
                add_control(ui)
            }));
        })
        .response;
    if let Some(helper) = helper {
        row.on_hover_text(helper);
    }
    // What the form refuses in this field, on the line right under it.
    if let Some(reason) =
        crate::workbench::surfaces::simulate::drafts::take_field_refusal(ui, label)
    {
        refusal_line(
            ui,
            &crate::workbench::surfaces::simulate::drafts::under_field(label, &reason),
        );
    }
    inner.expect("the row drew its control")
}

/// Why the field above cannot run, on the line under it: the error mark,
/// then the sentence, in the field's column. One line, wrapped only where
/// the column is too narrow for the sentence, so nothing of it is cut.
pub(in crate::workbench::surfaces::simulate) fn refusal_line(ui: &mut Ui, reason: &str) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let (label_left, value_left) = control_columns(ui, width);
    let side = rspice_ui_kit::widgets::PROBLEM_MARK_SIDE;
    let advance = rspice_ui_kit::widgets::PROBLEM_MARK_ADVANCE;
    let ink = t.color.err;
    let room = (width - value_left - advance - label_left).max(1.0);
    let galley = ui.painter().layout(
        reason.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        ink,
        room,
    );
    let line = rspice_ui_kit::panels::property_row_height(ui);
    let first = galley
        .rows
        .first()
        .map_or(galley.size().y, |row| row.rect().height());
    let pad = ((line - first) * 0.5).max(0.0);
    let height = line.max(galley.size().y + 2.0 * pad);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
    let announced = rspice_ui_kit::widgets::Problem::Failure.announce(reason);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
    });
    rspice_ui_kit::widgets::paint_problem_mark(
        ui.painter(),
        Rect::from_center_size(
            egui::pos2(
                rect.left() + value_left + side * 0.5,
                rect.top() + line * 0.5,
            ),
            vec2(side, side),
        ),
        rspice_ui_kit::widgets::Problem::Failure,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + value_left + advance, rect.top() + pad),
        galley,
        ink,
    );
}

/// What the form refuses in the row labelled `label` just drawn, on the line
/// under it, for a row not drawn through [`field_cell`]; and where a followed
/// finding is about that row, `control` brought into view with the keyboard
/// in it.
pub(in crate::workbench::surfaces::simulate) fn refusal_under(
    ui: &mut Ui,
    label: &str,
    control: &Response,
) {
    if crate::workbench::surfaces::simulate::drafts::take_focus(ui, label) {
        control.request_focus();
        control.scroll_to_me(Some(Align::Center));
    }
    if let Some(reason) =
        crate::workbench::surfaces::simulate::drafts::take_field_refusal(ui, label)
    {
        refusal_line(
            ui,
            &crate::workbench::surfaces::simulate::drafts::under_field(label, &reason),
        );
    }
}

/// [`field_cell`] whose row states a live fact about its value at the end of
/// its label column, faint: how many of the design's names it offers, where
/// the name it holds came from.
pub(super) fn stated_field<R>(
    ui: &mut Ui,
    label: &str,
    fact: &str,
    add_control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let width = ui.available_width();
    let (_, value_left) = control_columns(ui, width);
    let mut inner = None;
    let row = ui
        .scope(|ui| inner = Some(field_cell(ui, label, None, add_control)))
        .response
        .rect;
    let t = Tokens::get(ui.ctx());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let label_width = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            t.color.text_dim,
        )
        .size()
        .x;
    let right = row.left() + value_left - tokens::FORM_ROW_GAP;
    let room = (right - (row.left() + label_width + tokens::FORM_ROW_GAP)).max(0.0);
    let shown = rspice_ui_kit::panels::elide_text(ui, fact, &font, room);
    // The row's field stands a point in from its rect; the fact sits on the
    // field's centre line, as the label does.
    let centre = row.bottom() - rspice_ui_kit::panels::property_row_height(ui) * 0.5;
    ui.painter().text(
        egui::pos2(right, centre),
        egui::Align2::RIGHT_CENTER,
        shown,
        font,
        t.color.text_faint,
    );
    inner.expect("the row drew its control")
}

/// The space a field taller than one row keeps above and below itself, so
/// its control stands a form gap from the fields around it: theirs stand a
/// point in from their rows.
const TALL_FIELD_GAP: f32 = tokens::FORM_ROW_GAP - 1.0;

/// A field whose control is taller than one row: the label in the label
/// column on the control's first line, the control down the value column at
/// its own height.
pub(super) fn full_width_field<R>(
    ui: &mut Ui,
    label: &str,
    helper: Option<&str>,
    control_height: f32,
    add_control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let line = rspice_ui_kit::panels::property_row_height(ui);
    if control_height <= line + 0.5 {
        return field_cell(ui, label, helper, add_control);
    }
    let t = Tokens::get(ui.ctx());
    ui.add_space(TALL_FIELD_GAP);
    let width = ui.available_width();
    let (label_left, value_left) = control_columns(ui, width);
    let (rect, row) = ui.allocate_exact_size(vec2(width, control_height), egui::Sense::hover());
    let label_rect = Rect::from_min_max(
        egui::pos2(rect.left() + label_left, rect.top()),
        egui::pos2(
            rect.left() + value_left - tokens::FORM_ROW_GAP,
            rect.top() + line,
        ),
    );
    super::page_kit::paint_text(
        ui,
        label_rect,
        label,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_dim,
    );
    let field = Rect::from_min_max(
        egui::pos2(rect.left() + value_left, rect.top()),
        egui::pos2(
            (rect.left() + value_left + NAME_WELL_WIDTH).min(rect.right() - label_left),
            rect.bottom(),
        ),
    );
    let mut cell = ui.new_child(
        UiBuilder::new()
            .max_rect(field)
            .layout(Layout::top_down(Align::Min)),
    );
    if let Some(helper) = helper {
        row.on_hover_text(helper);
    }
    let inner = add_control(&mut cell);
    // What the form refuses in this field, on the line right under it.
    if let Some(reason) =
        crate::workbench::surfaces::simulate::drafts::take_field_refusal(ui, label)
    {
        refusal_line(
            ui,
            &crate::workbench::surfaces::simulate::drafts::under_field(label, &reason),
        );
    }
    ui.add_space(TALL_FIELD_GAP);
    inner
}

/// The kit's mono well, under the Simulate commit rule: it holds what is
/// typed while it has the keyboard and commits when it lets go. It is the
/// control height of the row it stands in, a field tall in a form's row.
pub(super) fn mono_input(ui: &mut Ui, label: &str, value: &mut String, width: f32) -> Response {
    crate::workbench::surfaces::simulate::drafts::text_field(ui, label, |ui| {
        let response = ui.add_sized(
            vec2(width, control_height(ui)),
            egui::TextEdit::singleline(value)
                .font(theme::field_mono())
                .vertical_align(Align::Center)
                .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0)),
        );
        crate::ui::widgets::name_control(ui, &response, label);
        response
    })
}

pub(in crate::workbench::surfaces) fn input_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
) -> Response {
    field_cell(ui, label, None, |ui| {
        mono_input(ui, label, value, value_width(ui))
    })
}

/// [`input_row`] for a name, an expression or a list: a name's well.
pub(super) fn name_input_row(ui: &mut Ui, label: &str, value: &mut String) -> Response {
    field_cell(ui, label, None, |ui| {
        mono_input(ui, label, value, name_width(ui))
    })
}

/// [`name_input_row`] whose hover states a rule, as [`hinted_input_row`]'s
/// does.
pub(super) fn hinted_name_input_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
) -> Response {
    field_cell(ui, label, Some(hint), |ui| {
        mono_input(ui, label, value, name_width(ui))
    })
}

pub(in crate::workbench::surfaces) fn input_row_enabled(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    enabled: bool,
) -> Response {
    field_cell(ui, label, None, |ui| {
        ui.add_enabled_ui(enabled, |ui| mono_input(ui, label, value, value_width(ui)))
            .inner
    })
}

/// A well whose hint slot states a rule rather than the notation.
///
/// Most numeric fields have nothing to say in that slot but which notation
/// they take, and [`input_row`] says exactly that. A few have a
/// rule the label cannot carry and the value alone does not imply — a window
/// that overrides the count above it, a factor with a closed range, a control
/// only one mode reads — and for those the rule is worth more in the slot than
/// the notation is. Both accept the same spellings either way.
pub(super) fn hinted_input_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
) -> Response {
    field_cell(ui, label, Some(hint), |ui| {
        mono_input(ui, label, value, value_width(ui))
    })
}

/// The same field, offered or withheld by the mode that reads it.
pub(super) fn hinted_input_row_enabled(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    enabled: bool,
) -> Response {
    field_cell(ui, label, Some(hint), |ui| {
        ui.add_enabled_ui(enabled, |ui| mono_input(ui, label, value, value_width(ui)))
            .inner
    })
}

pub(in crate::workbench::surfaces) fn quantity_input_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Response {
    let response = input_row(ui, label, value);
    normalize_quantity_on_focus_loss(&response, value, kind, policy, locale);
    response
}

/// A quantity row whose helper states something the label cannot.
///
/// The ordinary row leaves its helper slot empty. A field where *leaving it
/// empty* selects a
/// behaviour has a fact the reader cannot infer from the label, and this is
/// where that fact goes: the caption row's right edge, beside the name of the
/// thing it qualifies, rather than as a note under the control where it would
/// read as advice about the form.
pub(super) fn hinted_quantity_input_row(
    ui: &mut Ui,
    label: &str,
    helper: &str,
    value: &mut String,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Response {
    let response = field_cell(ui, label, Some(helper), |ui| {
        mono_input(ui, label, value, value_width(ui))
    });
    normalize_quantity_on_focus_loss(&response, value, kind, policy, locale);
    response
}

/// The same hinted row, offered or withheld by the mode that reads it.
///
/// A field whose empty value selects a behaviour keeps saying so while it is
/// greyed: the reason it is disabled and the meaning of leaving it blank are
/// two different facts, and a reader needs both.
pub(super) fn hinted_quantity_input_row_enabled(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    helper: &str,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
    enabled: bool,
) -> Response {
    let response = field_cell(ui, label, Some(helper), |ui| {
        ui.add_enabled_ui(enabled, |ui| mono_input(ui, label, value, value_width(ui)))
            .inner
    });
    if enabled {
        normalize_quantity_on_focus_loss(&response, value, kind, policy, locale);
    }
    response
}

/// A domain selector, offered or withheld by the field that governs it.
pub(super) fn choice_row_enabled(
    ui: &mut Ui,
    label: &str,
    options: &[&str],
    value: &mut usize,
    enabled: bool,
) -> bool {
    if !enabled {
        let mut unchanged = *value;
        return ui
            .add_enabled_ui(false, |ui| choice_row(ui, label, options, &mut unchanged))
            .inner;
    }
    choice_row(ui, label, options, value)
}

pub(super) fn quantity_input_row_enabled(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
    enabled: bool,
) -> Response {
    let response = input_row_enabled(ui, label, value, enabled);
    if enabled {
        normalize_quantity_on_focus_loss(&response, value, kind, policy, locale);
    }
    response
}

pub(in crate::workbench::surfaces) fn choice_row(
    ui: &mut Ui,
    label: &str,
    options: &[&str],
    value: &mut usize,
) -> bool {
    choice_row_helped(ui, label, None, options, value)
}

/// [`choice_row`] whose hover says what the choices do, where the label
/// cannot.
pub(super) fn hinted_choice_row(
    ui: &mut Ui,
    label: &str,
    options: &[&str],
    value: &mut usize,
    hint: &str,
) -> bool {
    choice_row_helped(ui, label, Some(hint), options, value)
}

fn choice_row_helped(
    ui: &mut Ui,
    label: &str,
    helper: Option<&str>,
    options: &[&str],
    value: &mut usize,
) -> bool {
    field_cell(ui, label, helper, |ui| {
        let options = options
            .iter()
            .map(|option| (*option).to_owned())
            .collect::<Vec<_>>();
        let current = options.get(*value).map_or("Choose one", String::as_str);
        let salt = format!("analysis-field-{}-{label}", ui.id().value());
        let width = choice_width(ui);
        if let Some(index) = select(ui, &salt, label, current, &options, width) {
            *value = index;
            true
        } else {
            false
        }
    })
}

/// The carrier row the three periodic small-signal forms share.
///
/// A tolerance well whose emptiness selects the plan's own policy.
///
/// A blank well here is not an omission, it is the selection "whatever the
/// Solver options channel states deck-wide", and the empty well says `default`.
/// A written value is this analysis's own and needs no word beside it.
pub(super) fn plan_policy_tolerance_row(ui: &mut Ui, label: &str, value: &mut String) -> Response {
    field_cell(ui, label, None, |ui| {
        defaulted_input(ui, label, value, value_width(ui))
    })
}

/// What an empty well that takes a resolved value says, faint, inside itself.
const EMPTY_WELL_PLACEHOLDER: &str = "default";

/// A mono well that reads [`EMPTY_WELL_PLACEHOLDER`] while it is empty.
///
/// Emptiness is a setting on these wells: the value the plan or the engine
/// resolves applies. So the empty well names that setting, and a well holding
/// a value shows only the value, with no tag beside it.
pub(super) fn defaulted_input(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    width: f32,
) -> Response {
    placeholder_input(ui, label, value, width, EMPTY_WELL_PLACEHOLDER)
}

/// A mono well that reads `placeholder`, faint, while it is empty: what the
/// engine takes where the field states nothing, such as its own default.
pub(super) fn placeholder_input(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    width: f32,
    placeholder: &str,
) -> Response {
    let t = Tokens::get(ui.ctx());
    crate::workbench::surfaces::simulate::drafts::text_field(ui, label, |ui| {
        let response = ui.add_sized(
            vec2(width, control_height(ui)),
            egui::TextEdit::singleline(value)
                .font(theme::field_mono())
                .vertical_align(Align::Center)
                .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0))
                .hint_text(
                    egui::RichText::new(placeholder)
                        .font(theme::field_mono())
                        .color(t.color.text_faint),
                ),
        );
        crate::ui::widgets::name_control(ui, &response, label);
        response
    })
}

pub(super) fn enabled_choice_row(ui: &mut Ui, label: &str, enabled: &mut bool) -> bool {
    let mut selected = usize::from(!*enabled);
    let changed = choice_row(ui, label, XF_ENABLED_CHOICES, &mut selected);
    if changed {
        *enabled = selected == 0;
    }
    changed
}

pub(super) fn choice_row_with_disabled(
    ui: &mut Ui,
    label: &str,
    options: &[&str],
    value: &mut usize,
    disabled: &[(usize, &'static str)],
) -> bool {
    field_cell(ui, label, None, |ui| {
        let options = options
            .iter()
            .map(|option| (*option).to_owned())
            .collect::<Vec<_>>();
        let current = options.get(*value).map_or("Choose one", String::as_str);
        let salt = format!("analysis-field-disabled-{}-{label}", ui.id().value());
        let width = choice_width(ui);
        if let Some(index) =
            select_with_disabled(ui, &salt, label, current, &options, disabled, width)
        {
            *value = index;
            true
        } else {
            false
        }
    })
}

pub(super) fn mono_input_with_suffix(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    suffix: &'static str,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let suffix_font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let suffix_width = ui
        .painter()
        .layout_no_wrap(suffix.to_owned(), suffix_font.clone(), t.color.text_dim)
        .size()
        .x;
    // A value's well, and its unit after it, across the form's value column.
    let width = value_width(ui);
    ui.allocate_ui_with_layout(
        vec2(width, control_height(ui)),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = ENVELOPE_INLINE_CONTROL_GAP;
            let input_width = (width - suffix_width - ENVELOPE_INLINE_CONTROL_GAP).max(1.0);
            let response = mono_input(ui, label, value, input_width);
            let (suffix_rect, _) = ui
                .allocate_exact_size(vec2(suffix_width, control_height(ui)), egui::Sense::hover());
            ui.painter().text(
                suffix_rect.center(),
                egui::Align2::CENTER_CENTER,
                suffix,
                suffix_font,
                t.color.text_dim,
            );
            response
        },
    )
    .inner
}

/// Rewrite a quantity field on focus loss, but only where the operator's
/// spelling and the schema's reading of it are two different numbers.
///
/// The one rule for every quantity row on this form. A field holds the draft
/// text the deck is generated from, so what it says has to mean the same thing
/// to `parse_si_value` — which is what the controller reads it back with — as
/// it did to the reader who typed it. Where it already does, and `5ms`, `2u`
/// and `1e-3` all do, the spelling belongs to the operator and nothing here
/// touches it.
///
/// Where it does not, the field is rewritten, because a field that reads one
/// value and runs another is the worse failure. Three spellings this form
/// accepts are not deck spellings: a comma decimal separator under a locale
/// that allows one, a temperature carrying its unit (`25 °C`, `77 °F` — the
/// draft is bare Celsius), and an angular frequency in `rad/s`. Those are
/// written back through [`format_engineering`], the deck's own formatter.
///
/// Rewriting always would leave `5.00000000000000010e-3` behind when `5ms` is
/// typed into Stop time and Tab pressed, while `2u` beside it stayed untouched:
/// a field that could not be relied on to hold what was typed into it, in the
/// one notation the row's own helper text advertises.
pub(super) fn normalize_quantity_on_focus_loss(
    response: &Response,
    value: &mut String,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    if response.lost_focus() {
        normalize_quantity(value, kind, policy, locale);
    }
}

/// The rule itself, without the focus it is applied on.
///
/// Separated so it can be asked directly: whether a spelling survives is a
/// question about two parsers, and the cases worth pinning — a unit the deck
/// cannot read, a value it can — are not all reachable by typing into a
/// rendered field. Returns whether `value` was rewritten.
pub(crate) fn normalize_quantity(
    value: &mut String,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> bool {
    let Ok(parsed) = parse_ui_quantity(value, kind, policy, locale) else {
        // A field that does not parse keeps what was typed. The form states the
        // refusal beside it, and rewriting the text would take away the thing
        // the reader has to correct.
        return false;
    };
    let schema_value = if kind == QuantityInputKind::Temperature {
        parsed - 273.15
    } else {
        parsed
    };
    if schema_reads(value, schema_value) {
        return false;
    }
    *value = format_engineering(schema_value);
    true
}

/// Whether a draft reader would get `schema_value` back out of `text`.
///
/// Two readers, because two of them are in the controller: an analysis's
/// numeric drafts reach the engine through
/// [`crate::quantity::spice_value::parse_spice_value_checked`] on most paths
/// and through [`crate::simulation::dialog::parse_si_value`] on the rest, and
/// the two do not accept exactly the same spellings — `x` and `µ` are SI-side
/// only, `gig` and `tera` are SPICE-side. Asking both is the fail-closed
/// reading: a spelling is kept only where nothing downstream could read it as
/// something else.
///
/// Compared within a relative tolerance rather than by bits: each parser
/// reaches the number by its own arithmetic, and a field rewritten because two
/// of them rounded differently in the last place would be exactly the churn
/// this exists to stop.
fn schema_reads(text: &str, schema_value: f64) -> bool {
    let agrees = |read: f64| {
        read == schema_value || {
            let scale = read.abs().max(schema_value.abs());
            (read - schema_value).abs() <= scale * 1e-12
        }
    };
    crate::quantity::spice_value::parse_spice_value_checked(text).is_ok_and(agrees)
        && crate::simulation::dialog::parse_si_value(text).is_ok_and(agrees)
}

pub(in crate::workbench::surfaces) fn switch_row(
    ui: &mut Ui,
    label: &str,
    value: &mut bool,
) -> bool {
    field_cell(ui, label, None, |ui| {
        let row_size = vec2(ui.available_width(), control_height(ui));
        ui.allocate_ui_with_layout(row_size, Layout::left_to_right(Align::Center), |ui| {
            // The cell owns the full value column, but the switch keeps its
            // natural compact width at the leading edge. `add_sized` would
            // center its contents across an oversized half-column.
            //
            // Bare, because `field_cell` has already painted the caption over
            // it. What it announces is that caption and never its own state: a
            // switch named by the word it shows would say "Enabled", and a
            // reader could not tell which of a form's booleans they had
            // reached.
            super::page_kit::switch_cell(ui, label, value).changed()
        })
        .inner
    })
}

/// A switch whose hint slot says what turning it on produces.
///
/// [`switch_row`] leaves that slot empty. A switch whose whole point is an output the reader has to know where to look for —
/// the solver trace, which appears in the Console and nowhere else — says that
/// there instead.
pub(super) fn hinted_switch_row(ui: &mut Ui, label: &str, value: &mut bool, hint: &str) -> bool {
    field_cell(ui, label, Some(hint), |ui| {
        let row_size = vec2(ui.available_width(), control_height(ui));
        ui.allocate_ui_with_layout(row_size, Layout::left_to_right(Align::Center), |ui| {
            super::page_kit::switch_cell(ui, label, value).changed()
        })
        .inner
    })
}

pub(super) fn property_row(ui: &mut Ui, label: &str, value: &str) {
    let t = Tokens::get(ui.ctx());
    field_cell(ui, label, None, |ui| {
        let (rect, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), control_height(ui)),
            egui::Sense::hover(),
        );
        ui.painter().rect(
            rect,
            2.0,
            t.color.bg_inset,
            egui::Stroke::new(1.0, t.color.border),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            rect.left_center() + vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            value,
            theme::mono(tokens::FS_0, FontWeight::Regular),
            t.color.text,
        );
    });
}

/// A section of a form ("Noise", "Tone 2"): the kit's section band across
/// the editor, its rows under it.
pub(in crate::workbench::surfaces) fn sub_header(ui: &mut Ui, text: &str) {
    section_header(ui, text, None);
}

/// [`sub_header`] whose band says, at its trailing edge, in words, what
/// state the section is in ("On", "Off").
pub(in crate::workbench::surfaces) fn sub_header_words(ui: &mut Ui, text: &str, words: &str) {
    section_header_words(ui, text, Some(words));
}

/// A full-width line of prose under the rows it is about.
///
/// It takes the whole width and wraps rather than being clipped, because a
/// sentence that is cut off is worse than none.
fn field_prose(ui: &mut Ui, text: &str, color: egui::Color32) {
    ui.add_space(tokens::FORM_ROW_GAP);
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                .color(color),
        )
        .wrap(),
    );
}

/// A full-width advisory: something here will refuse the run. Its warning
/// mark says so; the words stay neutral.
pub(super) fn field_advisory(ui: &mut Ui, text: &str) {
    ui.add_space(tokens::FORM_ROW_GAP);
    super::page_kit::note_line(ui, text, super::page_kit::Tone::Warn);
}

/// A full-width note: something the design holds, which the reader may take or
/// leave.
///
/// Not [`field_advisory`], and the colour is the difference. Painting a fact in
/// the warning colour teaches a reader to stop believing the warning colour.
pub(in crate::workbench::surfaces) fn field_note(ui: &mut Ui, text: &str) {
    field_prose(ui, text, Tokens::get(ui.ctx()).color.text_dim);
}

/// A full-width ghost add/remove action line. Returns `true` on click.
pub(in crate::workbench::surfaces) fn action_line(ui: &mut Ui, label: &str) -> bool {
    action_line_enabled(ui, label, true)
}

/// The same line, offered or withheld.
///
/// A disabled line still announces itself, so the reason it is disabled has to
/// be painted beside it rather than left to the greying.
pub(super) fn action_line_enabled(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    ui.add_space(tokens::FORM_ROW_GAP);
    Button::new(label)
        .ghost()
        .enabled(enabled)
        .min_width(ui.available_width())
        .show(ui)
        .clicked()
}

pub(super) fn frequency_sweep_fields(
    ui: &mut Ui,
    sweep: &mut FrequencySweepDraft,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    quantity_input_row(
        ui,
        "Start",
        &mut sweep.start,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Stop",
        &mut sweep.stop,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    input_row(ui, sweep_point_field_label(sweep.sweep), &mut sweep.points);
    choice_row(ui, "Spacing", SWEEP_KINDS, &mut sweep.sweep);
}
