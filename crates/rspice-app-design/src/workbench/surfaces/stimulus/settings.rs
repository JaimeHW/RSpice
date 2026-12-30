//! What the stimulus is made of: its settings, in the right panel.
//!
//! One column, in the order a reader sets a source up: the shape's own
//! fields and the table or file some shapes carry, a bit sequence's jitter,
//! the operating point and the small-signal layer every source has, and the
//! distortion tones. Every field is one row: its label, its value and its
//! unit, each on the panel's one column for it.
//!
//! The fields come from the `PropertySheet` the registry already holds for
//! the component type, in that sheet's declared order, with that sheet's
//! labels, units, defaults and `required` marks. There is no second table of
//! parameter names here, and there must never be one: the sheet is what the
//! property dialog edits, what the netlister reads and what the engine
//! contract audits, so a field this panel invented would be a field nothing
//! else in the product knows about. The one exception is a second way of
//! typing the sheet's own fields, a pulse's frequency and duty cycle, which
//! the editor state declares ([`crate::workbench::state::derived_fields`]) and
//! which writes PER and PW and nothing else. A multi-tone sine's added tones
//! are its sheet's one `tones` field, edited as a table of its words
//! ([`super::tones`]), and a bit sequence's jitter is its sheet's "Jitter"
//! group.
//!
//! An empty field is not an unset field. It means "leave it to the engine",
//! and what the engine does then is the sheet's `default_value` for the ones
//! the netlister fills in and a substitution the engine contract states, on
//! the field itself, for the ones the parser resolves. That is why the hint is
//! the default rather than the word "optional".
//!
//! What the contract says about a field stands at the field: an error or a
//! warning under it, across the row, and a note behind an information mark
//! after its unit.

use egui::{Rect, Ui, UiBuilder, Vec2};
use rspice_ui_kit::panels::inspector::muted_inspector_copy;

use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusKind,
};
use crate::state::{PropertyDefinition, PropertySheet, PropertyValue};
use crate::ui::theme;
use crate::ui::tokens::{self, Tokens};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::{TONES_FIELD, derived_fields, read_field, tone_cells};

use super::super::super::design_system::{
    Fact, PANEL_INSET, PropertyRowAction, StatusMark, WorkbenchIcon, fact_rows_on, field_refusal,
    field_warning, fold_is_open, fold_pressed, paint_status_mark, property_label_font,
    property_label_width, property_row_combo_labelled, property_row_height,
    property_row_input_action_with_hint_labelled, property_row_input_with_hint_labelled,
    property_row_switch_labelled, property_row_width_for_label, remember_fold, section_header,
    section_header_folding, section_header_words,
};
use super::{Severity, StageAction, Subject};
use super::{data_file, pwl, tones};

/// The sheet group a bit sequence's jitter is in, which stands folded under
/// its other fields.
const JITTER_CATEGORY: &str = "Jitter";
/// The operating point and the small-signal layer, whichever family's sheet
/// declares them.
const BIAS_FIELDS: [&str; 3] = ["dc", "ac", "acphase"];
/// The two distortion tones.
const DISTORTION_FIELDS: [&str; 4] = [
    "distof1_mag",
    "distof1_phase",
    "distof2_mag",
    "distof2_phase",
];
/// What each distortion field's name starts with, which the head of its
/// section says too.
const DISTORTION_WORD: &str = "Distortion ";
/// Air between a value and its unit, and between the unit and a note's mark.
const UNIT_GAP: f32 = 5.0;
/// The side of a note's information mark.
const NOTE_MARK_SIDE: f32 = 12.0;

/// The settings of `subject`, down the panel.
pub(crate) fn show(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    actions: &mut Vec<StageAction>,
) {
    let Some(sheet) = cx
        .state
        .property_registry
        .get(subject.working.component_type())
    else {
        return;
    };
    let messages = cx.wb.messages();
    let family = subject.working.family();
    let shape = row_fields(sheet, subject);
    let bias = fields_of(sheet, &BIAS_FIELDS);
    let jitter = Fold::of(
        ui,
        subject,
        (jitter_id(), MessageId::StimulusJitterSection),
        if family == StimulusFamily::Prbs {
            jitter_fields(sheet)
        } else {
            Vec::new()
        },
    );
    let distortion = Fold::of(
        ui,
        subject,
        (distortion_id(), MessageId::StimulusDistortionSection),
        fields_of(sheet, &DISTORTION_FIELDS),
    );
    // A folded section lends its names to nothing: names that long would
    // strand the values above them half a panel from their labels.
    let shown = [
        shape.as_slice(),
        jitter.shown(),
        bias.as_slice(),
        distortion.shown(),
    ]
    .concat();
    let facts = data_file::fact_labels(family, messages);
    let columns = Columns::of(ui, subject, &shown, &facts);

    section_header_words(
        ui,
        &messages.text(MessageId::StimulusShapeSection),
        Some(family.plain_name()),
    );
    match family {
        StimulusFamily::Dc => {
            muted_inspector_copy(ui, &messages.text(MessageId::StimulusDcShapeNote));
        }
        StimulusFamily::Pwl => {
            field_rows(ui, cx, subject, columns, &shape, actions);
            pwl::points_editor(ui, cx, subject, actions);
        }
        StimulusFamily::PwlFile => {
            data_file::file_editor(ui, cx, subject, columns, &shape, actions);
        }
        StimulusFamily::WaveFile => {
            data_file::wave_editor(ui, cx, subject, columns, &shape, actions);
        }
        StimulusFamily::MultiTone => {
            field_rows(ui, cx, subject, columns, &shape, actions);
            tones::tones_editor(ui, cx, subject, actions);
        }
        _ => field_rows(ui, cx, subject, columns, &shape, actions),
    }
    jitter.show(ui, cx, subject, columns, actions);
    section_header(ui, &messages.text(MessageId::StimulusBiasSection), None);
    field_rows(ui, cx, subject, columns, &bias, actions);
    distortion.show(ui, cx, subject, columns, actions);
}

/// The fold that keeps the distortion tones.
fn distortion_id() -> egui::Id {
    egui::Id::new("workbench.stimulus.program.more")
}

/// The fold that keeps a bit sequence's jitter.
fn jitter_id() -> egui::Id {
    egui::Id::new("workbench.stimulus.program.more.jitter")
}

/// A section a reader rarely wants, folded under its head.
struct Fold<'a> {
    id: egui::Id,
    title: MessageId,
    fields: Vec<&'a PropertyDefinition>,
    /// As the reader left it, and always while a field in it has something to
    /// say, so a problem is never folded away.
    open: bool,
}

impl<'a> Fold<'a> {
    fn of(
        ui: &Ui,
        subject: &Subject,
        (id, title): (egui::Id, MessageId),
        fields: Vec<&'a PropertyDefinition>,
    ) -> Self {
        let open = fold_is_open(ui, id, false)
            || fields.iter().any(|definition| {
                subject
                    .field_findings(&definition.name)
                    .any(|finding| finding.severity != Severity::Note)
            });
        Self {
            id,
            title,
            fields,
            open,
        }
    }

    /// The fields on screen: none while it is folded.
    fn shown(&self) -> &[&'a PropertyDefinition] {
        if self.open { &self.fields } else { &[] }
    }

    fn show(
        &self,
        ui: &mut Ui,
        cx: &Cx<'_, DesignFeature>,
        subject: &Subject,
        columns: Columns,
        actions: &mut Vec<StageAction>,
    ) {
        if self.fields.is_empty() {
            return;
        }
        let head = section_header_folding(ui, &cx.wb.messages().text(self.title), None, self.open);
        if fold_pressed(&head) {
            remember_fold(ui, self.id, !self.open);
        }
        field_rows(ui, cx, subject, columns, self.shown(), actions);
    }
}

/// The panel's columns: every label starts and ends on one, every value is as
/// wide as the next, and every unit starts at one place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Columns {
    /// The label column's width.
    pub label: f32,
    /// The room after a value for its unit and a note's mark.
    trail: f32,
    /// Whether the labels are the short ones, for a panel too narrow to show
    /// the widest of them whole beside its value.
    short: bool,
}

impl Columns {
    /// The columns `fields` and the facts named `facts` share.
    ///
    /// One spelling for the whole panel: rows that spelled some names out and
    /// cut others short would read as two kinds of field.
    fn of(ui: &Ui, subject: &Subject, fields: &[&PropertyDefinition], facts: &[String]) -> Self {
        let trail = trail_width(ui, subject, fields);
        let widest = |short: bool| {
            let labels = fields
                .iter()
                .map(|definition| row_label(definition, short))
                .collect::<Vec<_>>();
            property_label_width(ui, labels.iter().chain(facts).map(String::as_str))
        };
        // What a row with its label column `label` wide needs over the room
        // the panel has.
        let over = |label: f32| {
            property_row_width_for_label(label) - 2.0 * PANEL_INSET + trail - ui.available_width()
        };
        let spelled_out = widest(false);
        if over(spelled_out) <= 0.0 {
            return Self {
                label: spelled_out,
                trail,
                short: false,
            };
        }
        let label = widest(true);
        Self {
            label: label - over(label).max(0.0),
            trail,
            short: true,
        }
    }
}

/// The room every row keeps after its value: the widest unit among the
/// fields, and a note's mark when any of them has a note.
fn trail_width(ui: &Ui, subject: &Subject, fields: &[&PropertyDefinition]) -> f32 {
    let unit = property_label_width(
        ui,
        fields.iter().filter_map(|definition| unit_of(definition)),
    );
    let noted = fields.iter().any(|definition| {
        subject
            .field_findings(&definition.name)
            .any(|finding| finding.severity == Severity::Note)
    });
    (if unit > 0.0 { UNIT_GAP + unit } else { 0.0 })
        + if noted {
            UNIT_GAP + NOTE_MARK_SIDE
        } else {
            0.0
        }
}

/// The unit a field is measured in, when it has one.
fn unit_of(definition: &PropertyDefinition) -> Option<&str> {
    definition
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|unit| !unit.is_empty())
}

/// Draw one row whose value stops where every value of the panel does, short
/// of the units. Returns what `add` returned and the row's own rectangle,
/// less the air above it.
pub(super) fn value_row<R>(
    ui: &mut Ui,
    columns: Columns,
    salt: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui) -> R,
) -> (R, Rect) {
    let room = ui.available_rect_before_wrap();
    let right = (room.right() - columns.trail).max(room.left());
    let row_height = property_row_height(ui);
    let drawn = ui.scope_builder(
        UiBuilder::new()
            .id_salt(salt)
            .max_rect(Rect::from_min_max(
                room.min,
                egui::pos2(right, room.bottom()),
            ))
            .layout(egui::Layout::top_down(egui::Align::Min)),
        add,
    );
    let bottom = drawn.response.rect.bottom();
    (
        drawn.inner,
        Rect::from_min_max(
            egui::pos2(room.left(), bottom - row_height),
            egui::pos2(right, bottom),
        ),
    )
}

/// `fields` down the panel, one row each, in the sheet's order.
pub(super) fn field_rows(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    columns: Columns,
    fields: &[&PropertyDefinition],
    actions: &mut Vec<StageAction>,
) {
    for definition in fields {
        let (_, row) = value_row(
            ui,
            columns,
            ("workbench.stimulus.setting", definition.name.as_str()),
            |ui| field_row(ui, cx, subject, definition, columns, actions),
        );
        label_tip(ui, definition, row, columns);
        paint_trail(ui, subject, definition, row, columns.trail);
        match field_problem(subject, &definition.name) {
            Some((Severity::Error, text)) => field_refusal(ui, Some(&text)),
            Some((_, text)) => field_warning(ui, &text),
            None => {}
        }
    }
}

/// What resting on a row's label says: the field's full name, where the
/// panel shows it short, and what the field is.
fn label_tip(ui: &Ui, definition: &PropertyDefinition, row: Rect, columns: Columns) {
    let mut lines = Vec::new();
    if RowLabel::of(ui, definition, columns).short {
        lines.push(definition.display_name.as_str());
    }
    let description = definition.description.trim();
    if !description.is_empty() {
        lines.push(description);
    }
    if lines.is_empty() {
        return;
    }
    let label = row.with_max_x(row.left() + columns.label);
    ui.interact(
        label,
        ui.id()
            .with(("workbench.stimulus.setting.label", definition.name.as_str())),
        egui::Sense::hover(),
    )
    .on_hover_ui(|ui| {
        ui.label(lines.join("\n"));
    });
}

/// The unit after the value of `row`, and the information mark a note stands
/// behind, in the `trail` the row leaves for them.
fn paint_trail(ui: &Ui, subject: &Subject, definition: &PropertyDefinition, row: Rect, trail: f32) {
    let tokens = Tokens::get(ui.ctx());
    if let Some(unit) = unit_of(definition) {
        ui.painter().text(
            egui::pos2(row.right() + UNIT_GAP, row.center().y),
            egui::Align2::LEFT_CENTER,
            unit,
            property_label_font(),
            tokens.color.text_faint,
        );
    }
    let notes = subject
        .field_findings(&definition.name)
        .filter(|finding| finding.severity == Severity::Note)
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    if notes.is_empty() {
        return;
    }
    // The mark sits at the trail's end, so marks line up down the panel
    // whether or not the field before them has a unit.
    let mark = Rect::from_center_size(
        egui::pos2(row.right() + trail - NOTE_MARK_SIDE * 0.5, row.center().y),
        Vec2::splat(NOTE_MARK_SIDE),
    );
    let response = ui.interact(
        mark.expand(3.0),
        ui.id()
            .with(("workbench.stimulus.setting.note", definition.name.as_str())),
        egui::Sense::hover(),
    );
    let text = notes.join("\n");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, format!("Note: {text}"))
    });
    paint_status_mark(
        ui.painter(),
        mark,
        StatusMark::Info,
        if response.hovered() {
            tokens.color.text
        } else {
            tokens.color.text_dim
        },
    );
    response.on_hover_text(text);
}

/// The worst problem the contract states at a field, and every problem of
/// that severity there, one to a line: what goes under the field.
fn field_problem(subject: &Subject, field: &str) -> Option<(Severity, String)> {
    let worst = subject
        .field_findings(field)
        .map(|finding| finding.severity)
        .filter(|severity| *severity != Severity::Note)
        .min()?;
    let text = subject
        .field_findings(field)
        .filter(|finding| finding.severity == worst)
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some((worst, text))
}

/// The fields of `names` this sheet declares, in that order.
fn fields_of<'a>(sheet: &'a PropertySheet, names: &[&str]) -> Vec<&'a PropertyDefinition> {
    names.iter().filter_map(|name| sheet.get(name)).collect()
}

/// A bit sequence's jitter fields, in the sheet's order.
fn jitter_fields(sheet: &PropertySheet) -> Vec<&PropertyDefinition> {
    sheet
        .iter()
        .filter(|definition| definition.category == JITTER_CATEGORY)
        .collect()
}

/// The rows of the shape's section: the sheet's fields, then the family's
/// other ways of typing them. A point list's own field is its table, and a
/// recording's channel is chosen from the channels it has.
fn row_fields<'a>(sheet: &'a PropertySheet, subject: &Subject) -> Vec<&'a PropertyDefinition> {
    let family = subject.working.family();
    match family {
        StimulusFamily::Dc => Vec::new(),
        StimulusFamily::Pwl => fields_of(sheet, &pwl::SCALAR_FIELDS),
        StimulusFamily::WaveFile => fields_of(sheet, &[data_file::FILE_FIELD]),
        _ => {
            let mut fields = shape_fields_of(sheet, &subject.working);
            fields.extend(derived_fields(family));
            fields
        }
    }
}

/// The sheet's own fields for this family's waveform, in its declared order.
///
/// Which categories those are is derived from the sheet rather than listed:
/// the family's primary field is the first positional argument of its card, so
/// the category that field sits in is the card's own group. Two families put
/// the positional tail of the same card in a second group — `PWL FILE`'s
/// import transform and `TRNOISE`'s random-telegraph triple — and those are
/// named, because nothing in the sheet says they belong to the card above
/// them.
fn shape_fields_of<'a>(
    sheet: &'a PropertySheet,
    record: &StimulusDefinition,
) -> Vec<&'a PropertyDefinition> {
    let primary =
        crate::properties::property_bridge::get_primary_property_name(record.component_type());
    let mut categories = sheet
        .get(primary)
        .map(|definition| definition.category.clone())
        .into_iter()
        .collect::<Vec<_>>();
    match record.family() {
        StimulusFamily::PwlFile => categories.push("Scaling".to_owned()),
        StimulusFamily::Trnoise => categories.push("Random telegraph".to_owned()),
        _ => {}
    }
    sheet
        .iter()
        .filter(|definition| categories.contains(&definition.category))
        .filter(|definition| !is_bias_field(&definition.name))
        .filter(|definition| !["name", "symbol", TONES_FIELD].contains(&definition.name.as_str()))
        .collect()
}

fn is_bias_field(name: &str) -> bool {
    BIAS_FIELDS.contains(&name) || DISTORTION_FIELDS.contains(&name)
}

/// Every field the panel edits for `record`, as the text in each is checked:
/// the operating point's and the small-signal layer's, the shape's and the
/// family's other ways of typing them.
pub(super) fn editable_fields(
    sheet: &PropertySheet,
    record: &StimulusDefinition,
) -> Vec<PropertyDefinition> {
    let mut fields = fields_of(sheet, &BIAS_FIELDS);
    fields.extend(fields_of(sheet, &DISTORTION_FIELDS));
    fields.extend(shape_fields_of(sheet, record));
    fields.extend(derived_fields(record.family()));
    if record.family() == StimulusFamily::Prbs {
        fields.extend(jitter_fields(sheet));
    }
    let mut fields: Vec<PropertyDefinition> = fields.into_iter().cloned().collect();
    if record.family() == StimulusFamily::MultiTone {
        fields.extend(tone_cells(record));
    }
    fields
}

/// The field an engine sentence is about: the first of the sheet's fields
/// whose card word (`TD`, `NT`, `R`) the sentence names as a word of its own.
pub(super) fn field_named_in(sheet: &PropertySheet, sentence: &str) -> Option<String> {
    let words = sentence
        .split(|c: char| !c.is_ascii_alphanumeric())
        .enumerate()
        .filter(|(_, word)| !word.is_empty())
        .collect::<Vec<_>>();
    sheet
        .iter()
        .filter_map(|definition| {
            let word = card_word(&definition.display_name)?;
            let at = words.iter().find(|(_, spoken)| *spoken == word)?.0;
            Some((at, definition.name.clone()))
        })
        .min_by_key(|(at, _)| *at)
        .map(|(_, name)| name)
}

/// One field, in whichever control its declared type calls for.
fn field_row(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    definition: &PropertyDefinition,
    columns: Columns,
    actions: &mut Vec<StageAction>,
) {
    let label = RowLabel::of(ui, definition, columns);
    match &definition.default_value {
        PropertyValue::Enum { options, .. } => {
            enum_row(ui, subject, definition, &label, options, actions);
        }
        PropertyValue::Boolean(_) => {
            boolean_row(ui, subject, definition, &label, actions);
        }
        _ => text_row(ui, cx, subject, definition, &label, actions),
    }
}

/// What a row paints for its name, and the width of the column it paints it in.
struct RowLabel {
    text: String,
    column: f32,
    /// Whether the row shows less than the field's name.
    short: bool,
}

impl RowLabel {
    fn of(ui: &Ui, definition: &PropertyDefinition, columns: Columns) -> Self {
        let text = row_label(definition, columns.short);
        let short = text != row_label(definition, false)
            || property_label_width(ui, [text.as_str()]) > columns.label + 0.5;
        Self {
            text,
            column: columns.label,
            short,
        }
    }
}

/// The label a row carries: the sheet's display name, marked when the field is
/// one the card cannot be written without.
///
/// `short` is the spelling for a panel too narrow for that name: the name
/// without the card's own word for the field, which the sheet states in
/// brackets after it (`Rise time (TR)` is `Rise time`), and a distortion
/// field's without the word the head of its section says. The full name stays
/// what the field announces and what its hover leads with.
fn row_label(definition: &PropertyDefinition, short: bool) -> String {
    let full = definition.display_name.as_str();
    let name = if short {
        let name = card_word(full)
            .and_then(|word| full.trim_end().strip_suffix(&format!("({word})")))
            .map_or(full, str::trim_end);
        name.strip_prefix(DISTORTION_WORD).unwrap_or(name)
    } else {
        full
    };
    if definition.required {
        format!("{name} *")
    } else {
        name.to_owned()
    }
}

/// The card's word for a field, where its display name ends with one.
fn card_word(display_name: &str) -> Option<&str> {
    let inner = display_name.trim_end().strip_suffix(')')?;
    let word = &inner[inner.rfind('(')? + 1..];
    (!word.is_empty()).then_some(word)
}

/// A free-text field, hinted with what the engine does when it is empty.
fn text_row(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    definition: &PropertyDefinition,
    label: &RowLabel,
    actions: &mut Vec<StageAction>,
) {
    let field = definition.name.as_str();
    if subject.read_only {
        read_only_row(ui, subject, definition, label);
        return;
    }
    let editing = subject.editing_field.as_deref() == Some(field);
    let mut text = if editing {
        cx.state
            .stimulus_editor
            .field_text(subject.held.id(), field)
            .unwrap_or_default()
            .to_owned()
    } else {
        subject.field(field)
    };
    // Red for an error at the field, from whichever source: text the editor
    // cannot read as a value, a value outside the sheet's range, or one the
    // engine refuses.
    let refused = subject
        .field_findings(field)
        .any(|finding| finding.blocking());
    let hint = default_hint(definition);
    let response = if field == data_file::FILE_FIELD {
        let (response, choose) = property_row_input_action_with_hint_labelled(
            ui,
            &label.text,
            &mut text,
            &hint,
            refused,
            PropertyRowAction {
                icon: WorkbenchIcon::Folder,
                label: &cx.wb.messages().text(MessageId::StimulusChooseFile),
                enabled: true,
                disabled_reason: None,
            },
            label.column,
        );
        if choose.clicked() {
            data_file::choose_file(ui, subject, actions);
        }
        response
    } else {
        property_row_input_with_hint_labelled(
            ui,
            &label.text,
            &mut text,
            &hint,
            refused,
            label.column,
        )
    };
    // A finding followed from the Problems page lands here, ready to type.
    if subject.focus_field.as_deref() == Some(field) {
        response.request_focus();
        response.scroll_to_me(None);
    }
    // Escape is the field's: it drops what was typed, and is no shortcut.
    crate::workbench::app_state::report_escape_owner(&response);
    warning_outline(ui, subject, field, &response, refused);
    // Whatever the row had room to paint, the field is announced by its name.
    let announced = row_label(definition, false);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(announced.as_str());
    });
    // The file's row says a name it had to shorten on hover by itself.
    let held = match field {
        data_file::FILE_FIELD => "",
        _ => text.as_str(),
    };
    let response = match hover_text(ui, definition, label.short, (held, response.rect)) {
        Some(hint) => response.on_hover_text(hint),
        None => response,
    };
    if response.lost_focus() {
        actions.push(left_field(ui, field, text));
    } else if response.changed() || response.gained_focus() {
        actions.push(StageAction::TypeField {
            field: field.to_owned(),
            value: text,
        });
    }
}

/// What leaving a text field asks: Escape drops what was typed, and any
/// other way out commits it.
fn left_field(ui: &Ui, field: &str, text: String) -> StageAction {
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        StageAction::CancelField
    } else {
        StageAction::CommitField {
            field: field.to_owned(),
            value: text,
        }
    }
}

/// A field of a project open read-only, drawn as the fact it is: what the
/// stimulus holds, or the default the engine takes when it holds nothing.
fn read_only_row(
    ui: &mut Ui,
    subject: &Subject,
    definition: &PropertyDefinition,
    label: &RowLabel,
) {
    let held = read_field(&subject.held, &definition.name);
    let value = if held.trim().is_empty() {
        default_hint(definition)
    } else {
        held
    };
    let _ = fact_rows_on(ui, &[Fact::code(&label.text, &value)], label.column);
}

/// A field whose sheet declares its choices.
fn enum_row(
    ui: &mut Ui,
    subject: &Subject,
    definition: &PropertyDefinition,
    label: &RowLabel,
    options: &[String],
    actions: &mut Vec<StageAction>,
) {
    let field = definition.name.as_str();
    if subject.read_only {
        read_only_row(ui, subject, definition, label);
        return;
    }
    let current = subject.field(field);
    let mut selected = if current.trim().is_empty() {
        options.first().cloned().unwrap_or_default()
    } else {
        current
    };
    let choices = options
        .iter()
        .map(|option| (option.clone(), option.clone()))
        .collect::<Vec<_>>();
    if property_row_combo_labelled(
        ui,
        &label.text,
        ("workbench.stimulus.program.enum", field),
        &mut selected,
        &choices,
        true,
        label.column,
    ) {
        actions.push(StageAction::CommitField {
            field: field.to_owned(),
            value: selected,
        });
    }
}

/// An on/off field, as the kit's switch: a press writes the other state.
fn boolean_row(
    ui: &mut Ui,
    subject: &Subject,
    definition: &PropertyDefinition,
    label: &RowLabel,
    actions: &mut Vec<StageAction>,
) {
    let field = definition.name.as_str();
    let authored = subject.field(field);
    let default_on = matches!(definition.default_value, PropertyValue::Boolean(true));
    let on = if authored.trim().is_empty() {
        default_on
    } else {
        authored.eq_ignore_ascii_case("true") || authored.trim() == "1"
    };
    let response =
        property_row_switch_labelled(ui, &label.text, on, !subject.read_only, label.column);
    if response.changed() {
        actions.push(StageAction::CommitField {
            field: field.to_owned(),
            value: (!on).to_string(),
        });
    }
}

/// Outline a field the contract warns about.
///
/// The same mark the kit already paints for a refusal, one tone down: a field
/// carries its own state, red for "this will not run" and amber for "this runs
/// and does something you may not have meant". A note is not outlined: it is
/// a remark, not a state the field is in.
///
/// Painted here rather than asked of the kit because the kit's row takes a
/// refusal as a flag, and widening that to a tone would move every property
/// row in the product for the sake of one panel.
fn warning_outline(
    ui: &Ui,
    subject: &Subject,
    field: &str,
    response: &egui::Response,
    already_marked: bool,
) {
    if already_marked
        || !subject
            .field_findings(field)
            .any(|finding| finding.severity == Severity::Warning)
    {
        return;
    }
    let tokens = Tokens::get(ui.ctx());
    ui.painter().rect_stroke(
        response.rect,
        tokens.radius,
        egui::Stroke::new(1.0, tokens.color.warn),
        egui::StrokeKind::Inside,
    );
}

/// What the engine does with this field when it is left empty.
///
/// The sheet's own default, which is what the netlister writes into the card's
/// positional slot; the parser's own substitutions are stated at the field,
/// from the engine contract.
pub(super) fn default_hint(definition: &PropertyDefinition) -> String {
    match &definition.default_value {
        PropertyValue::Expression(expression) => expression.clone(),
        other => other.display_string(),
    }
}

/// The hover text a field carries: its name when its label is short, its
/// own description, and all of what it holds when that is longer than the
/// field `shown` in: a path or a bit pattern. What the contract says is on the
/// field already, under it or behind its mark.
fn hover_text(
    ui: &Ui,
    definition: &PropertyDefinition,
    abbreviated: bool,
    (text, shown): (&str, Rect),
) -> Option<String> {
    let mut lines = Vec::new();
    if abbreviated {
        lines.push(definition.display_name.clone());
    }
    if !definition.description.trim().is_empty() {
        lines.push(definition.description.clone());
    }
    let held = ui
        .painter()
        .layout_no_wrap(
            text.to_owned(),
            theme::field_mono(),
            egui::Color32::PLACEHOLDER,
        )
        .size()
        .x;
    if held > shown.width() - 2.0 * tokens::FIELD_TEXT_INSET {
        lines.push(text.to_owned());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The unit a definition of this kind is measured in.
pub(super) const fn quantity_unit(kind: StimulusKind) -> &'static str {
    match kind {
        StimulusKind::Voltage => "V",
        StimulusKind::Current => "A",
    }
}
