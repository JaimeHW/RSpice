//! Symbol inspector presentation and source-bound edit drafts.

use super::interaction::{SymbolEditCapabilities, SymbolRequestSource};
use super::pin_fields::{PinField, orientation_label, pin_field_refusal, set_pin_field};
use super::session::{SymbolEditorSession, SymbolSelection};
use egui::Ui;
use rspice_design::symbol::edit::SymbolCommitIntent;
use rspice_design::symbol::{
    MAX_SYMBOL_PIN_NAME_BYTES, MAX_SYMBOL_TEXT_BYTES, SymbolAttributeKind, SymbolDash,
    SymbolDocument, SymbolEditorMetadata, SymbolFill, SymbolPin, SymbolPinElectricalKind,
    SymbolShape, SymbolStroke, SymbolStyle, SymbolTextAlign, SymbolTextRotation, SymbolTextSize,
    pin_name_syntax_refusal,
};
use rspice_design_model::{
    Point,
    cell_view::CellViewRef,
    port::{PortDirection, PortSpec},
    symbol_pin::{SymbolPinSide, SymbolPinStyle},
};
use rspice_ui_kit::panels::{
    PANEL_INSET, Problem, WorkbenchIcon, labeled_icon_button, panel_bleed, panel_inset,
    property_row, property_row_combo, property_row_combo_showing, property_row_input,
    property_row_problem, section_header, section_header_words,
};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};

/// The field-edit lifetime. Selection here identifies the draft, not a second selection owner.
#[derive(Debug, Clone, Default)]
pub struct SymbolInspectorSession {
    source: Option<SymbolRequestSource>,
    selection: SymbolSelection,
    scope: Option<egui::Id>,
    generation: u64,
    undo_recorded: bool,
}

impl SymbolInspectorSession {
    fn bind(&mut self, source: &SymbolRequestSource, selection: &SymbolSelection) {
        if self.source.as_ref() != Some(source) || &self.selection != selection {
            self.scope = Some(egui::Id::new((
                source.project,
                &source.document,
                source.design_epoch,
                source.document_epoch,
                source.window,
            )));
            self.generation = self.generation.wrapping_add(1);
            self.undo_recorded = false;
            self.source = Some(source.clone());
            self.selection = selection.clone();
        }
    }

    /// A successful host commit advances this field's source without splitting its undo group.
    pub fn accept_source(&mut self, source: SymbolRequestSource) {
        self.source = Some(source);
    }

    /// User navigation ends a field's focus lifetime and its undo group.
    pub fn end_field_edit(&mut self) {
        self.source = None;
        self.undo_recorded = false;
    }

    pub(super) fn resume_source(&mut self, source: &SymbolRequestSource) {
        if let Some(previous) = &self.source {
            let mut resumed = previous.clone();
            resumed.document_epoch = source.document_epoch;
            if &resumed == source {
                self.source = Some(resumed);
            }
        }
    }
}

/// A parameter of the symbol's form that a label can letter, with the
/// default the editor letters it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelParameter {
    pub name: String,
    pub default: String,
}

/// The host validates source and selection before recording history or publishing the draft.
#[derive(Debug)]
pub struct SymbolInspectorRequest {
    pub source: SymbolRequestSource,
    pub expected_selection: SymbolSelection,
    pub selection: SymbolSelection,
    pub session: SymbolInspectorSession,
    pub document: SymbolDocument,
    pub metadata: SymbolEditorMetadata,
    pub intent: SymbolCommitIntent,
    /// Each undo step the panel took, with the name Undo gives it.
    pub undo_before: Vec<(SymbolDocument, String)>,
    pub changed: bool,
    /// Why an edit typed or picked this frame was not taken, for the status
    /// line.
    pub refusal: Option<String>,
}

/// The symbol inspector. `ports` is the interface the symbol answers to, and
/// `interface_source` names what it is read from: the schematic, the compiled
/// module or the bound model. `in_place_on` names the instance the symbol is
/// edited in place at, while it is.
#[expect(
    clippy::too_many_arguments,
    reason = "the document and its metadata, the interface and what it is read from, its parameters, the session, what it may edit and where it is edited"
)]
pub fn show(
    ui: &mut Ui,
    source: SymbolRequestSource,
    mut document: SymbolDocument,
    mut metadata: SymbolEditorMetadata,
    ports: &[PortSpec],
    interface_source: &str,
    parameters: &[LabelParameter],
    editor: &SymbolEditorSession,
    capabilities: SymbolEditCapabilities,
    in_place_on: Option<&str>,
) -> SymbolInspectorRequest {
    let expected_selection = editor.effective_selection();
    let mut edit = InspectorEdit {
        selection: expected_selection.clone(),
        session: editor.inspector.clone(),
        undo_before: Vec::new(),
        refusal: None,
    };
    edit.session.bind(&source, &expected_selection);
    let mut changed = false;
    let mut intent = SymbolCommitIntent::default();
    let field_id = (
        "symbol-inspector",
        edit.session.scope,
        edit.session.generation,
    );
    ui.push_id(field_id, |ui| {
        hero(ui, &source.document, &document, ports, in_place_on);
        ui.add_enabled_ui(capabilities.edit, |ui| {
            let selection = edit.selection.clone();
            let total = selection.len();
            let only_pins = selection.shapes.is_empty() && selection.attributes.is_empty();
            // Nothing selected draws nothing: the hero and the definition
            // section are what the panel has to say about the symbol itself.
            if only_pins && !selection.pins.is_empty() {
                let names = selection.pins.iter().cloned().collect::<Vec<_>>();
                changed |= pin_section(
                    ui,
                    &mut edit,
                    &mut document,
                    &mut intent,
                    (ports, interface_source),
                    &names,
                );
            } else if total > 1 {
                multi_selection_section(
                    ui,
                    selection.pins.len(),
                    selection.shapes.len(),
                    selection.attributes.len(),
                );
                let shapes = selection.shapes.iter().copied().collect::<Vec<_>>();
                changed |= style_rows(ui, &mut edit, &mut document, &shapes);
            } else if let Some(index) = selection.shapes.iter().next() {
                changed |= shape_section(ui, &mut edit, &mut document, *index);
                changed |= style_rows(ui, &mut edit, &mut document, &[*index]);
            } else if let Some(kind) = selection.attributes.iter().next() {
                changed |= attribute_section(ui, &mut edit, &mut document, &mut metadata, *kind);
            }
        });
        // The pin list is the navigator's, including the ports no pin was
        // placed for: one list, in one place, rather than the same numbered
        // pins with the same marks on two panels at once.
        section_header(ui, "Parameters", None);
        ui.add_enabled_ui(capabilities.edit, |ui| {
            changed |= add_label_row(ui, &mut edit, &mut document, parameters);
        });
    });
    edit.session.selection = edit.selection.clone();
    SymbolInspectorRequest {
        source,
        expected_selection,
        selection: edit.selection,
        session: edit.session,
        document,
        metadata,
        intent,
        undo_before: edit.undo_before,
        changed,
        refusal: edit.refusal,
    }
}

struct InspectorEdit {
    selection: SymbolSelection,
    session: SymbolInspectorSession,
    undo_before: Vec<(SymbolDocument, String)>,
    refusal: Option<String>,
}

impl InspectorEdit {
    /// Record an undo step named for what the panel is editing: "Edit pin IN".
    fn record_undo(&mut self, document: &SymbolDocument) {
        let step = format!(
            "Edit {}",
            super::session::selection_subject(document, &self.selection)
        );
        self.undo_before.push((document.clone(), step));
    }
    /// Record one undo step called `step` for the open field or the pick
    /// just made, however many changes the field then takes.
    fn record_named_once(&mut self, before: &SymbolDocument, step: String) {
        if self.session.undo_recorded {
            return;
        }
        self.undo_before.push((before.clone(), step));
        self.session.undo_recorded = true;
    }
    /// The next change takes an undo step of its own: a pick is made, or a
    /// field stopped being typed into.
    fn end_undo_group(&mut self) {
        self.session.undo_recorded = false;
    }
    fn select_pin(&mut self, name: impl Into<String>) {
        self.selection = SymbolSelection::single_pin(name);
    }
}

// =============================================================================
// Hero
// =============================================================================

/// The symbol's header: its preview, where it lives, its name, and what it
/// holds or, edited in place, the instance it stands at.
fn hero(
    ui: &mut Ui,
    reference: &CellViewRef,
    document: &SymbolDocument,
    ports: &[PortSpec],
    in_place_on: Option<&str>,
) {
    let t = Tokens::get(ui.ctx());
    let inset = panel_inset(ui);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 64.0), egui::Sense::hover());
    // The band reaches the panel's edges; its text keeps the panel inset on
    // the right.
    let band = panel_bleed(ui, rect);
    let preview = egui::Rect::from_min_max(
        band.min,
        egui::pos2((band.left() + 82.0).min(band.right()), band.bottom()),
    );
    ui.painter().rect_filled(preview, 0.0, t.color.canvas_bg);
    ui.painter().vline(
        preview.right(),
        preview.y_range(),
        egui::Stroke::new(1.0, t.color.border),
    );
    ui.painter().hline(
        band.x_range(),
        band.bottom(),
        egui::Stroke::new(1.0, t.color.border),
    );
    super::draw_document_preview(
        ui.painter(),
        preview.shrink(14.0),
        document,
        ports,
        &reference.cell,
        t.color.symbol,
    );

    let text_left = preview.right() + PANEL_INSET;
    let painter = ui.painter().with_clip_rect(egui::Rect::from_x_y_ranges(
        text_left..=(rect.right() - inset).max(text_left),
        rect.y_range(),
    ));
    let at = |y: f32| egui::pos2(text_left, rect.top() + y);
    painter.text(
        at(12.0),
        egui::Align2::LEFT_CENTER,
        format!(
            "{} / {} · {}",
            reference.library,
            reference.cell,
            reference.view.to_ascii_uppercase()
        ),
        theme::mono(tokens::FS_0, FontWeight::Regular),
        t.color.text_dim,
    );
    painter.text(
        at(31.0),
        egui::Align2::LEFT_CENTER,
        &reference.cell,
        theme::sans(tokens::FS_2, FontWeight::SemiBold),
        t.color.text,
    );
    painter.text(
        at(49.0),
        egui::Align2::LEFT_CENTER,
        in_place_on.map_or_else(
            || document_counts(document),
            |instance| format!("In place on {instance}"),
        ),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_dim,
    );
}

/// What the symbol holds, as the header counts it: "1 pin · 3 body shapes".
pub fn document_counts(document: &SymbolDocument) -> String {
    use rspice_ui_kit::accessibility::counted;
    format!(
        "{} · {}",
        counted(document.pins.len(), "pin", "pins"),
        counted(document.body.len(), "body shape", "body shapes"),
    )
}

// =============================================================================
// Selection sections
// =============================================================================

/// Record one undo snapshot for the open inspector field, however many
/// keystrokes it receives.
fn record_once(edit: &mut InspectorEdit, before: &SymbolDocument) {
    if edit.session.undo_recorded {
        return;
    }
    edit.record_undo(before);
    edit.session.undo_recorded = true;
}

/// An editable integer coordinate. Illegal text is simply not applied; the
/// row keeps showing the value the document holds.
fn coordinate_row(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    before: &SymbolDocument,
    label: &str,
    value: &mut i32,
) -> bool {
    integer_row(ui, edit, before, label, value, |_| true)
}

/// An editable integer that `accepts` decides is legal. Illegal text is
/// marked and not applied; the row keeps showing the value the document
/// holds.
fn integer_row(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    before: &SymbolDocument,
    label: &str,
    value: &mut i32,
    accepts: impl Fn(i32) -> bool,
) -> bool {
    let id = ui.id().with(("symbol-coordinate", label));
    let mut buffer = ui
        .data_mut(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| value.to_string());
    let parse = |text: &str| {
        text.trim()
            .parse::<i32>()
            .ok()
            .filter(|number| accepts(*number))
    };
    let invalid = parse(&buffer).is_none();
    let response = property_row_input(ui, label, &mut buffer, invalid);
    let mut changed = false;
    if response.changed() {
        ui.data_mut(|data| data.insert_temp(id, buffer.clone()));
        if let Some(parsed) = parse(&buffer)
            && parsed != *value
        {
            record_once(edit, before);
            *value = parsed;
            changed = true;
        }
    }
    if response.lost_focus() {
        // The row shows the document's value again the moment the field is
        // not being typed into, and the next session starts a new undo step.
        ui.data_mut(|data| data.remove_temp::<String>(id));
        edit.session.undo_recorded = false;
    }
    changed
}

fn text_row(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    before: &SymbolDocument,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    value: &str,
    is_valid: impl Fn(&str) -> bool,
) -> Option<String> {
    let id = ui.id().with(("symbol-text", id_salt));
    let mut buffer = ui
        .data_mut(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| value.to_owned());
    let shown_invalid = !is_valid(buffer.trim());
    let response = property_row_input(ui, label, &mut buffer, shown_invalid);
    let mut accepted = None;
    if response.changed() {
        ui.data_mut(|data| data.insert_temp(id, buffer.clone()));
        // What the field holds now, not what it held before this frame's
        // typing: a name typed into an emptied field in one go, as an
        // on-screen keyboard sends a word, is taken.
        let trimmed = buffer.trim();
        if is_valid(trimmed) && trimmed != value {
            record_once(edit, before);
            accepted = Some(trimmed.to_owned());
        }
    }
    if response.lost_focus() {
        ui.data_mut(|data| data.remove_temp::<String>(id));
        edit.session.undo_recorded = false;
    }
    accepted
}

/// A pin's name IS its width, so the row that states the width points at the
/// field that changes it instead of offering a second one that could disagree.
const PIN_WIDTH_HINT: &str =
    "The name declares the width. Rename the pin to change the range it carries.";

/// The width row's value for one pin, or `None` when the pin declares no
/// range.
///
/// One bit is what every name that is not a range carries, so a row stating it
/// would be a row on every pin. The width is read from [`SymbolPin::vector`],
/// which reads the name — the form cannot show a width the netlister
/// disagrees with. The range itself is not repeated here: it is the Name field
/// directly above.
fn pin_width_row(pin: &SymbolPin) -> Option<String> {
    Some(format!("{} bits", pin.vector()?.width()))
}

/// What the integers on this panel's coordinate rows are counted in. The
/// terminal pitch is ten of them, which is what the canvas grid shows.
const COORDINATE_UNIT: &str = "grid units";

/// Whether `candidate` can name the pin at `order`, a pin that is its
/// symbol's own: not empty, short enough, free of control characters, no
/// other pin's name in any case, and a name the cell's schematic could take
/// for the port Create schematic pins makes of it.
pub fn pin_name_accepted(document: &SymbolDocument, order: usize, candidate: &str) -> bool {
    pin_name_problem(document, order, candidate).is_none()
}

/// Why `candidate` cannot name the pin at `order`, if it cannot.
fn pin_name_problem(
    document: &SymbolDocument,
    order: usize,
    candidate: &str,
) -> Option<&'static str> {
    if candidate.is_empty() {
        Some("A pin needs a name.")
    } else if candidate.len() > MAX_SYMBOL_PIN_NAME_BYTES {
        Some("That name is longer than a pin name can be.")
    } else if candidate.chars().any(char::is_control) {
        Some("A pin name cannot hold control characters.")
    } else if document
        .pins
        .iter()
        .enumerate()
        .any(|(index, pin)| index != order && pin.name.eq_ignore_ascii_case(candidate))
    {
        Some("Another pin already has that name.")
    } else if document
        .pins
        .get(order)
        .is_some_and(|pin| super::commands::bus_bit_taken(document, &pin.name, candidate))
    {
        Some("Another pin's bus already has that bit.")
    } else {
        pin_name_syntax_refusal(candidate)
    }
}

/// Where the interface a pin answers to is changed, as the read-only Name
/// and Direction rows say on hover.
fn interface_owner_hint(source: &str) -> String {
    match source {
        "module" => "The module's port sets this. Change it in the module's source.".to_owned(),
        "model" => "The subcircuit's pin sets this. Change it in the subcircuit.".to_owned(),
        _ => "The schematic's port sets this. Change the port in the schematic.".to_owned(),
    }
}

/// A port direction as the read-only Direction row states it.
const fn direction_word(direction: PortDirection) -> &'static str {
    match direction {
        PortDirection::In => "Input",
        PortDirection::Out => "Output",
        PortDirection::InOut => "Bidirectional",
        PortDirection::Supply => "Supply",
    }
}

/// `label` as an option reads in a list: its first letter capitalised.
fn sentence(label: &str) -> String {
    let mut letters = label.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// One value every pin at `indices` holds, or `None` where they differ.
fn shared_pin_value<T: PartialEq>(
    document: &SymbolDocument,
    indices: &[usize],
    value: impl Fn(&SymbolPin) -> T,
) -> Option<T> {
    let mut values = indices.iter().map(|&index| value(&document.pins[index]));
    let first = values.next()?;
    values.all(|other| other == first).then_some(first)
}

/// The selected pins' rows.
///
/// One pin shows its name and direction first. A pin its interface declares
/// states both as facts, read from the schematic's port, the module or the
/// subcircuit, which is where they change; a pin that is its symbol's own
/// (a symbol drawn before its cell has a schematic) has them editable, and
/// Create schematic pins carries them into the ports it makes. The order the
/// pins are netlisted in is the interface's.
///
/// Every pin, one or several, then shows its drawing rows: X, Y,
/// Orientation, Lead length, Style and Name shown. A value several pins
/// share shows; one they differ on reads "Mixed". An edit sets every
/// selected pin as one undo step, and one that would stand a terminal on
/// another's is refused with the canvas's own sentence.
fn pin_section(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    intent: &mut SymbolCommitIntent,
    (ports, interface_source): (&[PortSpec], &str),
    names: &[String],
) -> bool {
    let indices = document
        .pins
        .iter()
        .enumerate()
        .filter(|(_, pin)| {
            names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&pin.name))
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let Some(&order) = indices.first() else {
        return false;
    };
    let before = document.clone();
    let mut changed = false;
    if let [order] = indices[..] {
        section_header_words(ui, "Selected pin", None);
        changed |= pin_identity_rows(ui, edit, document, intent, (ports, interface_source), order);
    } else {
        section_header_words(
            ui,
            "Selected pins",
            Some(&rspice_ui_kit::accessibility::counted(
                indices.len(),
                "pin",
                "pins",
            )),
        );
    }
    let pins = indices
        .iter()
        .map(|&index| document.pins[index].name.clone())
        .collect::<Vec<_>>();
    let set = |edit: &mut InspectorEdit, document: &mut SymbolDocument, field: PinField| {
        match set_pin_field(document, &pins, field) {
            Ok(Some(step)) => {
                edit.record_named_once(&before, step);
                true
            }
            Ok(None) => false,
            Err(reason) => {
                edit.refusal = Some(reason);
                false
            }
        }
    };

    if indices
        .iter()
        .all(|&index| document.pins[index].position.is_some())
    {
        let x = shared_pin_value(document, &indices, |pin| pin.position.map(|tip| tip.x)).flatten();
        if let Some(value) = pin_number_row(ui, edit, ("pin-x", order), "X", x, |value| {
            pin_field_refusal(document, &pins, PinField::X(value))
        }) {
            changed |= set(edit, document, PinField::X(value));
        }
        let y = shared_pin_value(document, &indices, |pin| pin.position.map(|tip| tip.y)).flatten();
        if let Some(value) = pin_number_row(ui, edit, ("pin-y", order), "Y", y, |value| {
            pin_field_refusal(document, &pins, PinField::Y(value))
        }) {
            changed |= set(edit, document, PinField::Y(value));
        }
    }

    let side = shared_pin_value(document, &indices, |pin| pin.side);
    let side_options = SymbolPinSide::ALL
        .into_iter()
        .map(|side| (side.label().to_owned(), orientation_label(side).to_owned()))
        .collect::<Vec<_>>();
    let mut side_value = side.map(|side| side.label().to_owned()).unwrap_or_default();
    if property_row_combo_showing(
        ui,
        "Orientation",
        ("symbol-pin-orientation", order),
        &mut side_value,
        &side_options,
        MIXED,
        true,
    ) && let Some(new_side) = SymbolPinSide::ALL
        .into_iter()
        .find(|candidate| candidate.label() == side_value)
    {
        changed |= set(edit, document, PinField::Orientation(new_side));
        edit.end_undo_group();
    }

    let length = shared_pin_value(document, &indices, |pin| pin.length);
    if let Some(value) = pin_number_row(
        ui,
        edit,
        ("pin-lead", order),
        "Lead length",
        length,
        |value| pin_field_refusal(document, &pins, PinField::LeadLength(value)),
    ) {
        changed |= set(edit, document, PinField::LeadLength(value));
    }

    let style = shared_pin_value(document, &indices, |pin| pin.style);
    let style_options = SymbolPinStyle::ALL
        .into_iter()
        .map(|style| (style.label().to_owned(), sentence(style.label())))
        .collect::<Vec<_>>();
    let mut style_value = style
        .map(|style| style.label().to_owned())
        .unwrap_or_default();
    if property_row_combo_showing(
        ui,
        "Style",
        ("symbol-pin-style", order),
        &mut style_value,
        &style_options,
        MIXED,
        true,
    ) && let Some(new_style) = SymbolPinStyle::ALL
        .into_iter()
        .find(|candidate| candidate.label() == style_value)
    {
        changed |= set(edit, document, PinField::Style(new_style));
        edit.end_undo_group();
    }

    let shown = shared_pin_value(document, &indices, |pin| !pin.name_hidden);
    if rspice_ui_kit::panels::property_row_switch_noted(
        ui,
        "Name shown",
        shown.unwrap_or(false),
        true,
        shown.is_none().then_some(MIXED),
    )
    .changed()
    {
        changed |= set(edit, document, PinField::NameShown(!shown.unwrap_or(false)));
        edit.end_undo_group();
    }

    if let [order] = indices[..] {
        changed |= pin_problem_rows(
            ui,
            edit,
            document,
            &before,
            (ports, interface_source),
            order,
        );
    }
    changed
}

/// One pin's name, width and direction: facts read from the interface when
/// it declares the pin, the symbol's own to set when it does not.
fn pin_identity_rows(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    intent: &mut SymbolCommitIntent,
    (ports, interface_source): (&[PortSpec], &str),
    order: usize,
) -> bool {
    let before = document.clone();
    let current_name = document.pins[order].name.clone();
    let declared = ports
        .iter()
        .find(|port| port.name.eq_ignore_ascii_case(&current_name));
    let mut changed = false;
    if let Some(port) = declared {
        let hint = interface_owner_hint(interface_source);
        property_row(ui, "Name", &port.name).on_hover_text(&hint);
        if let Some(width) = pin_width_row(&document.pins[order]) {
            property_row(ui, "Width", &width).on_hover_text(PIN_WIDTH_HINT);
        }
        property_row(ui, "Direction", direction_word(port.direction)).on_hover_text(&hint);
        return false;
    }

    let id = ui.id().with(("symbol-text", ("pin-name", order)));
    let typed = ui.data_mut(|data| data.get_temp::<String>(id));
    if let Some(new_name) = text_row(
        ui,
        edit,
        &before,
        ("pin-name", order),
        "Name",
        &current_name,
        |candidate| pin_name_accepted(&before, order, candidate),
    ) {
        // Declared, not inferred: the commit carries the old name so every
        // placed instance's terminal follows the pin instead of detaching
        // from a name that no longer exists.
        intent
            .renames
            .insert(current_name.clone(), new_name.clone());
        document.pins[order].name = new_name.clone();
        edit.select_pin(new_name);
        changed = true;
    } else if let Some(typed) = ui
        .data_mut(|data| data.get_temp::<String>(id))
        .filter(|now| Some(now) != typed.as_ref())
    {
        // A name the row refuses says why on the status line as it is typed.
        edit.refusal = pin_name_problem(&before, order, typed.trim()).map(str::to_owned);
    }

    if let Some(width) = pin_width_row(&document.pins[order]) {
        property_row(ui, "Width", &width).on_hover_text(PIN_WIDTH_HINT);
    }

    let kind = SymbolPinElectricalKind::from_pin(&document.pins[order]);
    let mut electrical = kind.label().to_owned();
    let electrical_options = SymbolPinElectricalKind::ALL
        .into_iter()
        .map(|kind| (kind.label().to_owned(), kind.label().to_owned()))
        .collect::<Vec<_>>();
    if property_row_combo(
        ui,
        "Direction",
        ("symbol-pin-direction", order),
        &mut electrical,
        &electrical_options,
        true,
    ) && let Some(picked) = SymbolPinElectricalKind::ALL
        .into_iter()
        .find(|candidate| candidate.label() == electrical)
        && picked != kind
    {
        edit.undo_before.push((
            before.clone(),
            format!("Set direction of pin {current_name}"),
        ));
        let (electrical_type, direction) = picked.contract();
        document.pins[order].set_electrical_contract(electrical_type, direction);
        edit.end_undo_group();
        changed = true;
    }
    changed
}

/// The rows that state a pin's mismatch with its interface or the grid, and
/// nothing else. A pin the interface declares, placed on the terminal grid,
/// is the state every pin is in while nothing is wrong, and a row saying so
/// is a row on every pin.
fn pin_problem_rows(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    before: &SymbolDocument,
    (ports, interface_source): (&[PortSpec], &str),
    order: usize,
) -> bool {
    let active_name = document.pins[order].name.clone();
    if !ports
        .iter()
        .any(|port| port.name.eq_ignore_ascii_case(&active_name))
        && !ports.is_empty()
    {
        property_row_problem(
            ui,
            "Interface",
            &format!("not in {interface_source}"),
            Some(Problem::Warning),
        );
    }
    let placed = document.pins[order].position.is_some();
    let on_grid = document.pins[order].terminal_on_grid();
    if !placed || !on_grid {
        property_row_problem(
            ui,
            "Terminal",
            if placed { "off grid" } else { "unplaced" },
            Some(Problem::Warning),
        );
    }
    if !placed
        && labeled_icon_button(
            ui,
            WorkbenchIcon::Target,
            "Place on selected side",
            false,
            ui.available_width(),
        )
        .clicked()
    {
        edit.undo_before
            .push((before.clone(), format!("Place pin {active_name}")));
        let side = document.pins[order].side;
        document.place_pin_on_side(&active_name, side);
        edit.end_undo_group();
        return true;
    }
    false
}

/// A whole number on a pin row: the value every selected pin holds, or an
/// empty field reading "Mixed" while they differ. Typed text the pins can
/// take is answered as the value to set; text they cannot take is marked,
/// and the reason `refusal` gives is put on the status line.
fn pin_number_row(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    value: Option<i32>,
    refusal: impl Fn(i32) -> Option<String>,
) -> Option<i32> {
    let id = ui.id().with(("symbol-pin-number", id_salt));
    let mut buffer = ui
        .data_mut(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| value.map(|value| value.to_string()).unwrap_or_default());
    let parsed = buffer.trim().parse::<i32>().ok();
    let invalid =
        !buffer.trim().is_empty() && parsed.is_none_or(|number| refusal(number).is_some());
    let response = if value.is_none() {
        rspice_ui_kit::panels::property_row_input_with_hint(ui, label, &mut buffer, MIXED, invalid)
    } else {
        property_row_input(ui, label, &mut buffer, invalid)
    };
    let mut accepted = None;
    if response.changed() {
        ui.data_mut(|data| data.insert_temp(id, buffer.clone()));
        if let Ok(number) = buffer.trim().parse::<i32>() {
            match refusal(number) {
                Some(reason) => edit.refusal = Some(reason),
                None if Some(number) != value => accepted = Some(number),
                None => {}
            }
        }
    }
    if response.lost_focus() {
        // The row shows the pins' value again the moment the field is not
        // being typed into, and the next session starts a new undo step.
        ui.data_mut(|data| data.remove_temp::<String>(id));
        edit.end_undo_group();
    }
    accepted
}

/// The corners a closed outline needs, and the points an open line does.
const POLYGON_CORNERS: usize = 3;
const LINE_POINTS: usize = 2;

/// A line's or a polygon's points, one row each with its X and Y and a
/// button that removes it, and a row that adds one after the last. A line
/// keeps two points and a polygon three: their remove buttons stay greyed.
fn vertex_table(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    before: &SymbolDocument,
    shape: usize,
    points: &mut Vec<Point>,
    closed: bool,
) -> bool {
    let fewest = if closed { POLYGON_CORNERS } else { LINE_POINTS };
    let removable = points.len() > fewest;
    let reason = if closed {
        "A polygon keeps at least three corners"
    } else {
        "A line keeps at least two points"
    };
    let mut changed = false;
    let mut remove = None;
    for (row, point) in points.iter_mut().enumerate() {
        let id = ui.id().with(("symbol-vertex", shape, row));
        let mut buffers = [point.x, point.y].map(|value| value.to_string());
        for (axis, buffer) in buffers.iter_mut().enumerate() {
            if let Some(typed) = ui.data_mut(|data| data.get_temp::<String>(id.with(axis))) {
                *buffer = typed;
            }
        }
        let parsed = buffers
            .clone()
            .map(|buffer| buffer.trim().parse::<i32>().ok());
        let [x_text, y_text] = &mut buffers;
        let response = rspice_ui_kit::panels::property_row_pair_input(
            ui,
            &format!("Point {}", row + 1),
            [x_text, y_text],
            ["X", "Y"],
            parsed.map(|value| value.is_none()),
            Some(rspice_ui_kit::panels::PropertyRowAction {
                icon: WorkbenchIcon::Close,
                label: "Remove point",
                enabled: removable,
                disabled_reason: Some(reason),
            }),
        );
        for (axis, field) in [&response.first, &response.second].into_iter().enumerate() {
            if field.changed() {
                let typed = buffers[axis].clone();
                ui.data_mut(|data| data.insert_temp(id.with(axis), typed.clone()));
                let value = if axis == 0 {
                    &mut point.x
                } else {
                    &mut point.y
                };
                if let Ok(number) = typed.trim().parse::<i32>()
                    && number != *value
                {
                    record_once(edit, before);
                    *value = number;
                    changed = true;
                }
            }
            if field.lost_focus() {
                ui.data_mut(|data| data.remove_temp::<String>(id.with(axis)));
                edit.session.undo_recorded = false;
            }
        }
        if response.action.is_some_and(|action| action.clicked()) {
            remove = Some(row);
        }
    }
    if let Some(row) = remove {
        edit.record_undo(before);
        points.remove(row);
        edit.session.undo_recorded = false;
        changed = true;
    }
    if labeled_icon_button(
        ui,
        WorkbenchIcon::Add,
        "Add point",
        false,
        ui.available_width(),
    )
    .clicked()
    {
        // One terminal step on from the last point, where it is easy to
        // see and drag.
        let last = points.last().copied().unwrap_or_default();
        edit.record_undo(before);
        points.push(last + Point::new(rspice_design::symbol::SYMBOL_TERMINAL_GRID, 0));
        edit.session.undo_recorded = false;
        changed = true;
    }
    changed
}

/// The four orientations an arrow head takes, in quarter turns.
const ARROW_ROTATIONS: [i32; 4] = [0, 1, 2, 3];

/// A quarter-turn count in the degrees a designer reads it in.
fn arrow_rotation_label(quarters: i32) -> String {
    format!("{}\u{b0}", quarters.rem_euclid(4) * 90)
}

fn shape_kind(shape: &SymbolShape) -> &'static str {
    match shape {
        SymbolShape::Polyline { closed: true, .. } => "polygon",
        SymbolShape::Polyline { .. } => "polyline",
        SymbolShape::Rectangle { .. } => "rectangle",
        SymbolShape::Circle { .. } => "circle",
        SymbolShape::Arc { .. } | SymbolShape::Curve { .. } => "arc",
        SymbolShape::Arrow { .. } => "arrow",
        SymbolShape::Dot { .. } => "dot",
        SymbolShape::Text { .. } => "text",
        SymbolShape::Label { .. } => "label",
    }
}

/// The selected body shape. Body geometry is cosmetic: it never changes the
/// port contract, which the section says outright.
fn shape_section(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    index: usize,
) -> bool {
    let Some(shape) = document.body.get(index).cloned() else {
        return false;
    };
    let before = document.clone();
    section_header_words(
        ui,
        "Selected shape",
        Some(&format!("{} · {COORDINATE_UNIT}", shape_kind(&shape))),
    );

    let mut changed = false;
    let mut edited = shape;
    match &mut edited {
        SymbolShape::Polyline { points, closed, .. } => {
            changed |= vertex_table(ui, edit, &before, index, points, *closed);
            let mut is_closed = *closed;
            // A closed outline needs three corners; with two the switch
            // stays as it is.
            if rspice_ui_kit::widgets::switch_row(ui, "Closed", &mut is_closed)
                && (!is_closed || points.len() >= POLYGON_CORNERS)
            {
                record_once(edit, &before);
                *closed = is_closed;
                changed = true;
            }
        }
        SymbolShape::Rectangle { min, max, .. } => {
            // X and Y are the top-left corner, as the rectangle is drawn
            // from; each row changes its own measure and nothing else.
            let (mut x, mut y) = (min.x, min.y);
            let (mut width, mut height) = (max.x - min.x, max.y - min.y);
            if coordinate_row(ui, edit, &before, "X", &mut x) {
                *max = Point::new(x + width, max.y);
                min.x = x;
                changed = true;
            }
            if coordinate_row(ui, edit, &before, "Y", &mut y) {
                *max = Point::new(max.x, y + height);
                min.y = y;
                changed = true;
            }
            if integer_row(ui, edit, &before, "Width", &mut width, |width| width >= 1) {
                max.x = min.x + width;
                changed = true;
            }
            if integer_row(ui, edit, &before, "Height", &mut height, |height| {
                height >= 1
            }) {
                max.y = min.y + height;
                changed = true;
            }
        }
        SymbolShape::Circle { center, radius, .. } | SymbolShape::Dot { center, radius } => {
            changed |= coordinate_row(ui, edit, &before, "Center X", &mut center.x);
            changed |= coordinate_row(ui, edit, &before, "Center Y", &mut center.y);
            changed |= integer_row(ui, edit, &before, "Radius", radius, |radius| radius >= 1);
        }
        SymbolShape::Arc {
            center,
            radius,
            start_degrees,
            sweep_degrees,
            ..
        } => {
            changed |= coordinate_row(ui, edit, &before, "Center X", &mut center.x);
            changed |= coordinate_row(ui, edit, &before, "Center Y", &mut center.y);
            changed |= integer_row(ui, edit, &before, "Radius", radius, |radius| radius >= 1);
            changed |= integer_row(ui, edit, &before, "Start °", start_degrees, |degrees| {
                (-360..=360).contains(&degrees)
            });
            // Clockwise positive, as the arc tool draws it; a whole turn at
            // most, and never none.
            changed |= integer_row(ui, edit, &before, "Sweep °", sweep_degrees, |degrees| {
                degrees != 0 && (-360..=360).contains(&degrees)
            });
        }
        // A drawing's curve is not a whole-unit shape to retype; it can move.
        SymbolShape::Curve { curve, .. } => {
            let round = |value: f64| value.round() as i32;
            let (x, y) = (round(curve.center[0]), round(curve.center[1]));
            let (mut new_x, mut new_y) = (x, y);
            let moved = coordinate_row(ui, edit, &before, "Center X", &mut new_x)
                | coordinate_row(ui, edit, &before, "Center Y", &mut new_y);
            if moved {
                curve.center[0] += f64::from(new_x - x);
                curve.center[1] += f64::from(new_y - y);
                changed = true;
            }
        }
        SymbolShape::Arrow {
            tip,
            rotation_quarters,
        } => {
            changed |= coordinate_row(ui, edit, &before, "Tip X", &mut tip.x);
            changed |= coordinate_row(ui, edit, &before, "Tip Y", &mut tip.y);
            // Degrees, in the four the shape has: a quarter turn is a unit
            // nothing else on a schematic is measured in.
            let mut rotation = arrow_rotation_label(*rotation_quarters);
            if property_row_combo(
                ui,
                "Rotation",
                ("symbol-arrow-rotation", index),
                &mut rotation,
                &ARROW_ROTATIONS
                    .iter()
                    .map(|degrees| {
                        (
                            arrow_rotation_label(*degrees),
                            arrow_rotation_label(*degrees),
                        )
                    })
                    .collect::<Vec<_>>(),
                true,
            ) && let Some(quarters) = ARROW_ROTATIONS
                .iter()
                .find(|degrees| arrow_rotation_label(**degrees) == rotation)
            {
                record_once(edit, &before);
                *rotation_quarters = *quarters;
                changed = true;
            }
        }
        SymbolShape::Text {
            anchor,
            text,
            size,
            align,
            rotation,
        } => {
            if let Some(value) = text_row(
                ui,
                edit,
                &before,
                ("symbol-body-text", index),
                "Text",
                text,
                |value| {
                    value.len() <= MAX_SYMBOL_TEXT_BYTES && !value.chars().any(char::is_control)
                },
            ) {
                *text = value;
                changed = true;
            }
            changed |= run_rows(ui, edit, &before, index, "text", (size, align, rotation));
            changed |= coordinate_row(ui, edit, &before, "Anchor X", &mut anchor.x);
            changed |= coordinate_row(ui, edit, &before, "Anchor Y", &mut anchor.y);
        }
        // The parameter is what the label is; picking another is adding
        // another label. What it letters on a sheet is the instance's value.
        SymbolShape::Label {
            anchor,
            parameter,
            size,
            align,
            rotation,
            shown,
            ..
        } => {
            property_row(ui, "Parameter", parameter);
            let mut show = *shown;
            if rspice_ui_kit::widgets::switch_row(ui, "Show on instances", &mut show) {
                let step = if show { "Show label" } else { "Hide label" };
                edit.undo_before.push((before.clone(), step.to_owned()));
                *shown = show;
                changed = true;
            }
            changed |= run_rows(ui, edit, &before, index, "label", (size, align, rotation));
            changed |= coordinate_row(ui, edit, &before, "Anchor X", &mut anchor.x);
            changed |= coordinate_row(ui, edit, &before, "Anchor Y", &mut anchor.y);
        }
    }
    if changed {
        document.body[index] = edited;
    }
    changed
}

/// Size, Align and Rotation for a text run or a label, `noun` naming which
/// in the undo step a turn takes.
fn run_rows(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    before: &SymbolDocument,
    index: usize,
    noun: &str,
    (size, align, rotation): (
        &mut SymbolTextSize,
        &mut SymbolTextAlign,
        &mut SymbolTextRotation,
    ),
) -> bool {
    let mut changed = false;
    let mut size_value = size.label().to_owned();
    let size_options = SymbolTextSize::ALL
        .into_iter()
        .map(|option| (option.label().to_owned(), option.label().to_owned()))
        .collect::<Vec<_>>();
    if property_row_combo(
        ui,
        "Size",
        ("symbol-text-size", index),
        &mut size_value,
        &size_options,
        true,
    ) && let Some(picked) = SymbolTextSize::ALL
        .into_iter()
        .find(|option| option.label() == size_value)
    {
        record_once(edit, before);
        *size = picked;
        changed = true;
    }
    let mut align_value = align.label().to_owned();
    let align_options = SymbolTextAlign::ALL
        .into_iter()
        .map(|option| (option.label().to_owned(), option.label().to_owned()))
        .collect::<Vec<_>>();
    if property_row_combo(
        ui,
        "Align",
        ("symbol-text-align", index),
        &mut align_value,
        &align_options,
        true,
    ) && let Some(picked) = SymbolTextAlign::ALL
        .into_iter()
        .find(|option| option.label() == align_value)
    {
        record_once(edit, before);
        *align = picked;
        changed = true;
    }
    let mut rotation_value = rotation.label().to_owned();
    let rotation_options = SymbolTextRotation::ALL
        .into_iter()
        .map(|option| (option.label().to_owned(), option.label().to_owned()))
        .collect::<Vec<_>>();
    if property_row_combo(
        ui,
        "Rotation",
        ("symbol-text-rotation", index),
        &mut rotation_value,
        &rotation_options,
        true,
    ) && let Some(picked) = SymbolTextRotation::ALL
        .into_iter()
        .find(|option| option.label() == rotation_value)
    {
        edit.undo_before
            .push((before.clone(), format!("Rotate {noun}")));
        *rotation = picked;
        changed = true;
    }
    changed
}

fn attribute_section(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    metadata: &mut SymbolEditorMetadata,
    kind: SymbolAttributeKind,
) -> bool {
    let Some(index) = metadata
        .attributes
        .iter()
        .position(|attribute| attribute.kind == kind)
    else {
        return false;
    };
    let before = document.clone();
    let mut changed = false;
    section_header_words(
        ui,
        "Selected attribute",
        Some(&format!("{} · {COORDINATE_UNIT}", kind.key())),
    );

    let current_value = metadata.attributes[index].default_value.clone();
    if let Some(value) = text_row(
        ui,
        edit,
        &before,
        ("attribute-value", kind),
        "Default value",
        &current_value,
        |value| value.len() <= MAX_SYMBOL_TEXT_BYTES && !value.chars().any(char::is_control),
    ) {
        metadata.attributes[index].default_value = value;
        changed = true;
    }

    // One control with one label. The row used to be a hand-built pair off
    // the grid whose tick box re-labelled itself "Shown" / "Hidden", saying
    // twice what the tick already said.
    let mut shown = metadata.attributes[index].shown;
    if rspice_ui_kit::widgets::switch_row(ui, "Show on instances", &mut shown) {
        record_once(edit, &before);
        metadata.attributes[index].shown = shown;
        document.show_on_instances(kind, shown);
        document.place_attribute(kind, metadata.attributes[index].position);
        changed = true;
    }

    let mut position = metadata.attributes[index].position;
    let moved = coordinate_row(ui, edit, &before, "Position X", &mut position.x)
        | coordinate_row(ui, edit, &before, "Position Y", &mut position.y);
    if moved {
        metadata.attributes[index].position = position;
        document.place_attribute(kind, position);
        changed = true;
    }
    changed
}

/// What a style row shows while the shapes it edits disagree.
const MIXED: &str = "Mixed";

/// The one value every entry of `values` holds, or `None` when they differ.
fn shared<T: Copy + PartialEq>(values: &[T]) -> Option<T> {
    let first = *values.first()?;
    values.iter().all(|value| *value == first).then_some(first)
}

/// A choice among `options` for every shape a style row edits, reading
/// [`MIXED`] while they disagree. Answers the option picked this frame.
fn style_choice<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &str,
    values: &[T],
    options: &[T],
    name: fn(T) -> &'static str,
) -> Option<T> {
    let current = shared(values);
    let shown = current.map_or(MIXED, name);
    let mut selected = shown.to_owned();
    let entries = options
        .iter()
        .map(|option| (name(*option).to_owned(), name(*option).to_owned()))
        .collect::<Vec<_>>();
    let picked = property_row_combo_showing(
        ui,
        label,
        ("symbol-style", label),
        &mut selected,
        &entries,
        shown,
        true,
    );
    options
        .iter()
        .copied()
        .find(|option| picked && name(*option) == selected)
}

/// Stroke, Dash and Fill for the body shapes at `indices`: the one selected,
/// or every one of several at once. Fill is offered only when every shape
/// has an inside to paint. Each pick is one undo step, named for the row.
fn style_rows(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    indices: &[usize],
) -> bool {
    let styled = indices
        .iter()
        .copied()
        .filter(|index| {
            document
                .body
                .get(*index)
                .is_some_and(|shape| shape.style().is_some())
        })
        .collect::<Vec<_>>();
    if styled.is_empty() {
        return false;
    }
    let styles = styled
        .iter()
        .filter_map(|index| document.body[*index].style())
        .collect::<Vec<_>>();
    let mut changed = false;
    if let Some(stroke) = style_choice(
        ui,
        "Stroke",
        &styles.iter().map(|style| style.stroke).collect::<Vec<_>>(),
        &SymbolStroke::ALL,
        SymbolStroke::label,
    ) {
        changed |= restyle(edit, document, &styled, "Set stroke", |style| {
            style.stroke = stroke;
        });
    }
    if let Some(dash) = style_choice(
        ui,
        "Dash",
        &styles.iter().map(|style| style.dash).collect::<Vec<_>>(),
        &SymbolDash::ALL,
        SymbolDash::label,
    ) {
        changed |= restyle(edit, document, &styled, "Set dash", |style| {
            style.dash = dash;
        });
    }
    if styled.iter().all(|index| document.body[*index].is_closed())
        && let Some(fill) = style_choice(
            ui,
            "Fill",
            &styles.iter().map(|style| style.fill).collect::<Vec<_>>(),
            &SymbolFill::ALL,
            SymbolFill::label,
        )
    {
        changed |= restyle(edit, document, &styled, "Set fill", |style| {
            style.fill = fill;
        });
    }
    changed
}

/// Applies `apply` to the style of every shape at `indices` as one undo
/// step named `step`; no step when nothing changes.
fn restyle(
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    indices: &[usize],
    step: &str,
    apply: impl Fn(&mut SymbolStyle),
) -> bool {
    let before = document.clone();
    for index in indices {
        if let Some(style) = document
            .body
            .get_mut(*index)
            .and_then(SymbolShape::style_mut)
        {
            apply(style);
        }
    }
    if *document == before {
        return false;
    }
    edit.undo_before.push((before, step.to_owned()));
    true
}

/// More than one object: the count, and nothing else. Which kinds they are is
/// in the navigator's lists, and the instruction that used to sit here told a
/// reader to do what the next click does anyway.
fn multi_selection_section(ui: &mut Ui, pins: usize, shapes: usize, attributes: usize) {
    let total = pins + shapes + attributes;
    section_header(ui, "Selection", Some(&format!("{total} selected")));
}

/// Places a label for a parameter of the symbol's form that has none yet,
/// below the value and every label already placed, and selects it.
fn add_label_row(
    ui: &mut Ui,
    edit: &mut InspectorEdit,
    document: &mut SymbolDocument,
    parameters: &[LabelParameter],
) -> bool {
    let labelled = |name: &str| {
        document.body.iter().any(|shape| {
            matches!(shape, SymbolShape::Label { parameter, .. } if parameter.eq_ignore_ascii_case(name))
        })
    };
    let open = parameters
        .iter()
        .filter(|parameter| !labelled(&parameter.name))
        .collect::<Vec<_>>();
    let options = open
        .iter()
        .map(|parameter| (parameter.name.clone(), parameter.name.clone()))
        .collect::<Vec<_>>();
    let mut picked = String::new();
    let shown = if parameters.is_empty() {
        "no parameters"
    } else if open.is_empty() {
        "every parameter has one"
    } else {
        "choose a parameter"
    };
    if !property_row_combo_showing(
        ui,
        "Add label",
        "symbol-add-label",
        &mut picked,
        &options,
        shown,
        !open.is_empty(),
    ) {
        return false;
    }
    let Some(parameter) = open.iter().find(|parameter| parameter.name == picked) else {
        return false;
    };
    let lowest = document
        .body
        .iter()
        .filter_map(|shape| match shape {
            SymbolShape::Label { anchor, .. } => Some(anchor.y),
            _ => None,
        })
        .chain([document.value_anchor.y])
        .max()
        .unwrap_or_default();
    edit.undo_before
        .push((document.clone(), "Add label".to_owned()));
    document.body.push(SymbolShape::Label {
        anchor: Point::new(document.value_anchor.x, lowest + LABEL_PITCH),
        parameter: parameter.name.clone(),
        default: parameter.default.clone(),
        size: SymbolTextSize::Normal,
        align: SymbolTextAlign::Left,
        rotation: SymbolTextRotation::R0,
        shown: true,
    });
    edit.selection = SymbolSelection::single_shape(document.body.len() - 1);
    true
}

/// How far below the value, and below each other, new labels are placed:
/// one terminal pitch, a line of normal-size type.
const LABEL_PITCH: i32 = 10;

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::symbol::SymbolPin;
    use rspice_design_model::port::PortDirection;

    /// The row is `declared_width` in words: the name decides the width, and
    /// the form has no second answer. A pin that declares no range shows no
    /// row rather than one stating the obvious, and the row never repeats the
    /// range itself, which is the Name field directly above it.
    #[test]
    fn the_pin_width_row_states_what_the_name_declares() {
        for (name, expected) in [("DATA[3:0]", "4 bits"), ("ADDR<0:7>", "8 bits")] {
            let pin = SymbolPin::new(name, PortDirection::InOut, None);
            assert_eq!(pin_width_row(&pin).as_deref(), Some(expected));
            assert_eq!(pin.width(), rspice_design_model::bus::declared_width(name));
        }

        for scalar in ["EN", "DATA[3]", "bias_1"] {
            let pin = SymbolPin::new(scalar, PortDirection::In, None);
            assert_eq!(pin_width_row(&pin), None, "{scalar}");
            assert_eq!(pin.width(), 1, "{scalar}");
        }
    }

    /// An arrow's orientation reads in degrees, which is how every other
    /// rotation in the editor reads. "Quarter turns" was the stored unit
    /// shown raw, and the four values it takes are the whole range.
    #[test]
    fn an_arrows_rotation_reads_in_degrees() {
        assert_eq!(
            ARROW_ROTATIONS.map(arrow_rotation_label).to_vec(),
            ["0\u{b0}", "90\u{b0}", "180\u{b0}", "270\u{b0}"]
        );
        // A document written with a turn count outside the range still lands
        // on one of the four the combo offers.
        assert_eq!(arrow_rotation_label(5), "90\u{b0}");
        assert_eq!(arrow_rotation_label(-1), "270\u{b0}");
    }

    /// A row edits several shapes at once and names their one value only
    /// when they all hold it.
    #[test]
    fn a_style_row_names_a_value_only_when_every_shape_holds_it() {
        assert_eq!(shared(&[SymbolStroke::Heavy]), Some(SymbolStroke::Heavy));
        assert_eq!(
            shared(&[SymbolDash::Dotted, SymbolDash::Dotted]),
            Some(SymbolDash::Dotted)
        );
        assert_eq!(shared(&[SymbolFill::None, SymbolFill::Solid]), None);
        assert_eq!(shared::<SymbolFill>(&[]), None);
    }
}
