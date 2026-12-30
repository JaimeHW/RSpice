//! Select — the design-system dropdown: an inset UI-text well with a chevron,
//! opening a token-styled option list. Returns the picked index.

use egui::{Id, Sense, Shape, Stroke, Ui, WidgetInfo, WidgetType, vec2};

use crate::theme;
use crate::tokens::{MENU_SEPARATOR_HEIGHT, Tokens};
use crate::widgets::type_ahead::TypeAhead;

/// Where a value starts inside the well and inside a drop-down row.
const VALUE_INSET: f32 = 8.0;
/// The well's right end the chevron keeps clear of the value.
const CHEVRON_ROOM: f32 = 24.0;
/// Options a drop-down shows before its list scrolls.
const SELECT_VISIBLE_OPTIONS: usize = 12;
/// Least air between a choice's name and the detail set at its row's end.
const DETAIL_GAP: f32 = 12.0;
/// What a panel popup's own frame and its gap from the well take of the room
/// beside the well.
const PANEL_POPUP_MARGIN: f32 = 16.0;
/// The widest a select's list grows past its trigger to show a long choice
/// whole; one longer still is cut in its middle, whole on hover.
const LIST_MAX_WIDTH: f32 = 420.0;

/// The open chevron a select draws at its trailing edge, centred on `center`.
/// Stroked, not filled: egui's own filled triangle is what set an old combo
/// box apart from this design system's selects.
/// The chevron a select draws after its value, centred on `center`.
pub fn paint_select_chevron(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let (cx, cy) = (center.x, center.y - 0.5);
    painter.add(Shape::line(
        vec![
            egui::pos2(cx - 3.5, cy - 1.5),
            egui::pos2(cx, cy + 2.5),
            egui::pos2(cx + 3.5, cy - 1.5),
        ],
        Stroke::new(1.4, color),
    ));
}

pub struct SelectOutput {
    pub picked: Option<usize>,
    pub response: egui::Response,
}

/// Render a select control showing `selected`; returns `Some(index)` when
/// an option is picked this frame.
pub fn select(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
) -> Option<usize> {
    select_with_response(ui, id_salt, accessible_label, selected, options, width).picked
}

/// Select control with individually unavailable choices. Disabled options
/// remain visible to preserve the authored domain and expose a precise reason,
/// but cannot be selected by pointer or keyboard.
pub fn select_with_disabled(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    disabled: &[(usize, &'static str)],
    width: f32,
) -> Option<usize> {
    select_with_disabled_response(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        disabled,
        width,
    )
    .picked
}

/// [`select_with_disabled`] with the control's response, for a form that
/// gives the select its first focus.
pub fn select_with_disabled_response(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    disabled: &[(usize, &'static str)],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        false,
        disabled,
        &[],
        None,
        false,
    )
    .0
}

pub fn select_with_response(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        false,
        &[],
        &[],
        None,
        false,
    )
    .0
}

/// [`select_with_response`] whose value stands in the faint tone while
/// `muted`: a value that follows another setting rather than one chosen
/// here, beside a field whose own figure is faint for the same reason. The
/// well and its chevron keep their look.
pub fn select_with_response_muted(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
    muted: bool,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        false,
        &[],
        &[],
        None,
        muted,
    )
    .0
}

/// [`select_with_response`] at the height of a compact button, for a select
/// that stands among the compact buttons of a header row: the row's
/// controls are one height, its select no taller than its buttons.
pub fn compact_select_with_response(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        true,
        &[],
        &[],
        None,
        false,
    )
    .0
}

/// [`compact_select_with_response`] with no well: its value and chevron
/// alone, on a hover fill while the pointer is on it. For a choice in a row
/// of plain text that shows as a select only while its row is in use, where
/// a well would box the row's one control apart from the words around it.
pub fn flat_select_with_response(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
) -> SelectOutput {
    select_with_look(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        true,
        &[],
        &[],
        None,
        false,
        Well::Flat,
    )
    .0
}

/// [`select_with_details`] whose well says the chosen name alone: a detail
/// stands in the open list only, dim after the names, and the list is wide
/// enough for both. A name too long for its place is cut at its end, where
/// a name says least, and is read whole by resting the pointer on it.
pub fn select_named_with_details(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    details: &[String],
    width: f32,
) -> SelectOutput {
    select_with_look(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        false,
        &[],
        details,
        None,
        false,
        Well::NameAlone,
    )
    .0
}

/// How a select's well stands on its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Well {
    /// A field, saying the chosen value and its detail.
    Field,
    /// No well: the value and the chevron alone.
    Flat,
    /// A field, saying the chosen name and nothing of its detail.
    NameAlone,
}

/// `text` as it fits in `width`, for a value of a select drawn as `well`: a
/// name is cut at its end, any other value in its middle.
fn fitted_value(
    ui: &Ui,
    well: Well,
    text: &str,
    font: &egui::FontId,
    ink: egui::Color32,
    width: f32,
) -> String {
    if well == Well::NameAlone {
        crate::panels::elide_text(ui, text, font, width)
    } else {
        super::middle_elided(ui, text, font, ink, width)
    }
}

/// [`compact_select_with_response`] printing its choices in the chips' mono
/// face: the select for a line of chips and compact controls, where every
/// control is one height and prints in one size of type.
pub fn compact_select_mono_with_response(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::chip_mono(),
        true,
        &[],
        &[],
        None,
        false,
    )
    .0
}

/// [`compact_select_mono_with_response`] whose value stands in the faint
/// tone while `muted`: a choice not yet made, said in words in its place.
pub fn compact_select_mono_with_response_muted(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
    muted: bool,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::chip_mono(),
        true,
        &[],
        &[],
        None,
        muted,
    )
    .0
}

/// [`select_with_response`] whose choices each carry a detail set dim after
/// the names, as a version beside the name it qualifies: `details[i]` goes
/// with `options[i]`, and an empty one leaves its row plain. The details
/// start at one place, after the widest name, in the list and in the well,
/// which says the chosen one's. Where a row
/// cannot hold both whole, the detail gives way and the name keeps the room:
/// a name cut short to fit its version reads as another name.
pub fn select_with_details(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    details: &[String],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        false,
        &[],
        details,
        None,
        false,
    )
    .0
}

/// The width a [`select`] needs to say each of `options` whole: the widest in
/// the field face, with the room before it and the chevron's after.
#[must_use]
pub fn select_width(ui: &Ui, options: &[String]) -> f32 {
    widest_option(ui, options, &theme::field_sans()) + VALUE_INSET + CHEVRON_ROOM
}

/// The width a [`compact_select_mono_with_response`] needs to say each of
/// `options` whole: the widest in the face it prints them in, with the room
/// before it and the chevron's after.
#[must_use]
pub fn compact_select_mono_width(ui: &Ui, options: &[String]) -> f32 {
    widest_option(ui, options, &theme::chip_mono()) + VALUE_INSET + CHEVRON_ROOM
}

/// The width an [`editable_select_mono`] needs to say each of `options`
/// whole: the widest in the mono field face, with the room before it and
/// the chevron's after.
#[must_use]
pub fn editable_select_mono_width(ui: &Ui, options: &[String]) -> f32 {
    widest_option(ui, options, &theme::field_mono()) + VALUE_INSET + CHEVRON_ROOM
}

/// The width a [`select`] needs to say `selected` whole: the value in the
/// field face, with the room before it and the chevron's after. A
/// [`squeezing_row`] that runs short of room shrinks its selects toward it.
#[must_use]
pub fn select_value_width(ui: &Ui, selected: &str) -> f32 {
    value_width(ui, selected, &theme::field_sans())
}

/// The width a select printing `selected` in `font` needs to say it whole.
fn value_width(ui: &Ui, selected: &str, font: &egui::FontId) -> f32 {
    text_width(ui, selected, font) + VALUE_INSET + CHEVRON_ROOM
}

/// The width of `options` in `font` with their details in a column after
/// them.
fn widest_detailed(ui: &Ui, options: &[String], details: &[String], font: &egui::FontId) -> f32 {
    let details = match widest_option(ui, details, font) {
        0.0 => 0.0,
        width => width + DETAIL_GAP,
    };
    widest_option(ui, options, font) + details
}

/// Where the details of `options` start in a row that holds `room`: after
/// the widest name, or as far before that as the widest detail needs.
fn detail_column(
    ui: &Ui,
    options: &[String],
    details: &[String],
    font: &egui::FontId,
    room: f32,
) -> f32 {
    if details.is_empty() {
        return 0.0;
    }
    let names = widest_option(ui, options, font) + DETAIL_GAP;
    names.min(room - widest_option(ui, details, font))
}

/// The widest of `options` in `font`, rounded up to a whole point.
fn widest_option(ui: &Ui, options: &[String], font: &egui::FontId) -> f32 {
    options
        .iter()
        .map(|option| text_width(ui, option, font))
        .fold(0.0, f32::max)
}

/// `text`'s width in `font`, rounded up to a whole point.
fn text_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
        .size()
        .x
        .ceil()
}

/// What the selects of a [`squeezing_row`] took in it, summed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RowSelects {
    /// The widths they stood at.
    drawn: f32,
    /// The widths their callers gave them.
    full: f32,
    /// The widths their values need.
    natural: f32,
}

/// The squeeze a row being drawn puts on the selects in it: the share of
/// what each could give up that it keeps, and what they took so far.
#[derive(Clone, Copy, Debug, Default)]
struct Squeeze {
    keep: f32,
    selects: RowSelects,
}

/// Where the squeeze of the row being drawn on `layer` is kept while it is
/// drawn. Lists and menus opened from the row stand on layers of their own,
/// so the selects in them keep their widths.
fn squeeze_id(layer: egui::LayerId) -> Id {
    Id::new("rspice.select.squeeze").with(layer)
}

/// A left-to-right row of controls, drawn by `add`, whose selects give up
/// room when the row runs short of it. While the row has room, each select
/// stands at the width its caller gives it. Once it runs short, every
/// select shrinks toward the width its current value needs, by the same
/// share of what it could give up, as far as the row needs; a row whose own
/// controls fold some away for want of room measures its selects at their
/// values' widths with [`select_value_width`], so they shrink before
/// anything folds. The row is measured as it was last drawn.
pub fn squeezing_row<R>(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let id = ui.id().with(("rspice.select.squeezing-row", id_salt));
    let room = ui.available_width();
    let last = ui.data(|data| data.get_temp::<(f32, RowSelects)>(id));
    let keep = last.map_or(1.0, |(width, selects)| kept_share(room, width, selects));
    let active = squeeze_id(ui.layer_id());
    let outer = ui.data_mut(|data| {
        let outer = data.remove_temp::<Squeeze>(active);
        data.insert_temp(
            active,
            Squeeze {
                keep,
                selects: RowSelects::default(),
            },
        );
        outer
    });
    let start = ui.cursor().left();
    let inner = add(ui);
    let width = (ui.cursor().left() - start - ui.spacing().item_spacing.x).max(0.0);
    let selects = ui.data_mut(|data| {
        let squeeze = data.remove_temp::<Squeeze>(active).unwrap_or_default();
        if let Some(outer) = outer {
            data.insert_temp(active, outer);
        }
        squeeze.selects
    });
    let measured = (width, selects);
    if last != Some(measured) {
        ui.data_mut(|data| data.insert_temp(id, measured));
        // The row stands where this measure puts it on the next frame.
        ui.ctx().request_repaint();
    }
    inner
}

/// A [`select`] only as wide as it needs to say `selected`, whose list is as
/// wide as its widest choice.
pub fn narrow_select(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
) -> Option<usize> {
    let active = squeeze_id(ui.layer_id());
    let outer = ui.data_mut(|data| {
        let outer = data.get_temp::<Squeeze>(active);
        data.insert_temp(
            active,
            Squeeze {
                keep: 0.0,
                selects: RowSelects::default(),
            },
        );
        outer
    });
    let width = select_width(ui, options);
    let picked = select(ui, id_salt, accessible_label, selected, options, width);
    ui.data_mut(|data| {
        data.remove::<Squeeze>(active);
        if let Some(outer) = outer {
            data.insert_temp(active, outer);
        }
    });
    picked
}

/// The share of what a row's selects could give up that they keep in
/// `room`, where the row last stood `width` wide with `selects` in it: all
/// of it while the row fits with them at their full widths, none once it
/// no longer fits with them at their values' widths, and between those
/// what fits.
fn kept_share(room: f32, width: f32, selects: RowSelects) -> f32 {
    let others = width - selects.drawn;
    let spare = selects.full - selects.natural;
    if others + selects.full <= room || spare <= 0.0 {
        return 1.0;
    }
    ((room - others - selects.natural) / spare).clamp(0.0, 1.0)
}

/// The width a select given `full` stands at, saying `selected` in `font`:
/// `full`, unless it stands in a [`squeezing_row`] that has run short of
/// room, where it shrinks toward its value's width.
fn squeezed(ui: &Ui, full: f32, selected: &str, font: &egui::FontId) -> f32 {
    let active = squeeze_id(ui.layer_id());
    let Some(mut squeeze) = ui.data(|data| data.get_temp::<Squeeze>(active)) else {
        return full;
    };
    let natural = value_width(ui, selected, font).min(full);
    let drawn = (natural + (full - natural) * squeeze.keep).round();
    squeeze.selects.drawn += drawn;
    squeeze.selects.full += full;
    squeeze.selects.natural += natural;
    ui.data_mut(|data| data.insert_temp(active, squeeze));
    drawn
}

/// [`select_with_details`] at the height of a compact button, printing its
/// choices in the chips' mono face: for a select that stands in a row of a
/// dense list, where the row is no taller for it and the select reads as
/// the value it stands in for.
pub fn compact_select_mono_with_details(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    details: &[String],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::chip_mono(),
        true,
        &[],
        details,
        None,
        false,
    )
    .0
}

/// Mockup-authored engineering-field select. Field values and options use the
/// same mono face as adjacent exact-value inputs without changing toolbar or
/// navigation selects globally.
pub fn select_mono_with_response(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
) -> SelectOutput {
    select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_mono(),
        false,
        &[],
        &[],
        None,
        false,
    )
    .0
}

/// What an [`editable_select_mono`] did this frame.
pub struct EditableSelectOutput {
    /// The option picked from the list; writing it is the caller's.
    pub picked: Option<usize>,
    /// The value well's response: typed text is applied when it is
    /// released, as from any field.
    pub field: egui::Response,
}

/// A combo box whose value is typed or picked: the mono value well, with a
/// select's chevron at its trailing edge opening the list of `options`.
///
/// A select offers only what its list holds; this takes a name as typed,
/// for a value the list cannot know of ahead of time, and lists the ones it
/// can. `hint` stands faint in the well while `value` is empty. The list
/// opens from the chevron, or from the down arrow while the well has focus.
pub fn editable_select_mono(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    value: &mut String,
    hint: &str,
    options: &[String],
    width: f32,
) -> EditableSelectOutput {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let value_font = theme::field_mono();
    let field = ui.add_sized(
        vec2(width, super::control_height(ui)),
        egui::TextEdit::singleline(value)
            .id(ui.make_persistent_id(("rspice.editable_select", id_salt)))
            .font(value_font.clone())
            .hint_text(
                egui::RichText::new(hint)
                    .font(value_font.clone())
                    .color(c.text_faint),
            )
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin {
                left: VALUE_INSET as i8,
                right: CHEVRON_ROOM as i8,
                top: 4,
                bottom: 4,
            }),
    );
    super::name_control(ui, &field, accessible_label);
    let rect = field.rect;
    let popup_id = ui.make_persistent_id(("rspice.select", id_salt));
    // Over the well's trailing edge, laid after it so the chevron, not the
    // text, takes a press there.
    let chevron = ui.interact(
        egui::Rect::from_min_max(
            egui::pos2((rect.right() - CHEVRON_ROOM).max(rect.left()), rect.top()),
            rect.max,
        ),
        popup_id.with("chevron"),
        Sense::click(),
    );
    let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    chevron.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Button,
            ui.is_enabled(),
            format!("{accessible_label} choices"),
        )
    });
    ui.ctx()
        .accesskit_node_builder(chevron.id, |node| node.set_expanded(open));
    paint_select_chevron(
        ui.painter(),
        egui::pos2(rect.right() - 11.0, rect.center().y),
        if chevron.hovered() {
            c.text
        } else {
            c.text_dim
        },
    );
    if chevron.clicked() {
        egui::Popup::toggle_id(ui.ctx(), popup_id);
    } else if !open
        && field.has_focus()
        && ui.input(|input| input.key_pressed(egui::Key::ArrowDown))
    {
        egui::Popup::open_id(ui.ctx(), popup_id);
    }
    let current = value.trim().to_owned();
    let mut picked = None;
    egui::Popup::from_response(&field)
        .id(popup_id)
        .open_memory(None)
        .layout(egui::Layout::top_down_justified(egui::Align::LEFT))
        .align(egui::RectAlign::BOTTOM_START)
        .width(rect.width())
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .style(super::menu_style)
        .show(|ui| {
            ui.set_min_width(rect.width());
            ui.spacing_mut().item_spacing.y = 0.0;
            picked = option_list(
                ui,
                id_salt,
                accessible_label,
                &current,
                options,
                &[],
                &[],
                &value_font,
                Well::Field,
            );
        });
    EditableSelectOutput { picked, field }
}

/// One switch at the foot of a select's list, under a rule: a setting that
/// widens every choice above it rather than being one more of them, such as a
/// signal browser showing its internal nodes whatever kind it lists.
#[derive(Debug, Clone, Copy)]
pub struct SelectSwitch<'a> {
    pub label: &'a str,
    pub on: bool,
}

/// [`select`] whose list ends with `switch`. Returns the picked index, and
/// whether the switch was flipped this frame. Flipping it leaves the list
/// open, so the reader sees the tick land and the view behind it change;
/// picking a choice closes it as any select does.
pub fn select_with_switch(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    switch: SelectSwitch<'_>,
    width: f32,
) -> (Option<usize>, bool) {
    let (output, switched) = select_with_font(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        theme::field_sans(),
        false,
        &[],
        &[],
        Some(switch),
        false,
    );
    (output.picked, switched)
}

/// The well every select stands in: the inset fill, and a border that
/// strengthens as the pointer comes over it.
fn paint_well(painter: &egui::Painter, t: &Tokens, rect: egui::Rect, hover: f32) {
    painter.rect(
        rect,
        t.radius,
        t.color.bg_inset,
        Stroke::new(
            1.0,
            theme::mix(t.color.border, t.color.border_strong, hover),
        ),
        egui::StrokeKind::Inside,
    );
}

/// A select whose list is the caller's own panel: the same well, `width`
/// wide and showing `selected`, opening a popup that holds whatever `add`
/// draws (a mode, a filter and a table, say) rather than a column of
/// options.
///
/// The popup spans what `span` answers, asked only while it is open so a
/// panel measured from what it holds costs nothing while closed. It opens
/// above the well when there is more room above it than below, as it does
/// for a row near a panel's foot. `add` is given the height it may fill
/// before what it draws has to scroll. The popup stays open while it is
/// used, and closes on a press outside it or on Escape. Returns the well's
/// response and what `add` returned, while the popup is open.
pub fn select_panel<R>(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    width: f32,
    span: impl FnOnce(&Ui) -> egui::Rangef,
    add: impl FnOnce(&mut Ui, f32) -> R,
) -> (egui::Response, Option<R>) {
    let t = Tokens::get(ui.ctx());
    let font = theme::field_sans();
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, super::control_height(ui)), Sense::click());
    response.widget_info(|| {
        WidgetInfo::labeled(WidgetType::ComboBox, ui.is_enabled(), accessible_label)
    });
    let hover =
        ui.ctx()
            .animate_bool_with_time(response.id, response.hovered(), ui.style().animation_time);
    let shown = super::middle_elided(
        ui,
        selected,
        &font,
        t.color.text,
        (rect.width() - VALUE_INSET - CHEVRON_ROOM).max(1.0),
    );
    let response = if shown == selected {
        response
    } else {
        response.on_hover_text(selected)
    };
    let painter = ui.painter();
    paint_well(painter, &t, rect, hover);
    painter
        .with_clip_rect(rect.with_max_x((rect.right() - CHEVRON_ROOM).max(rect.left())))
        .text(
            egui::pos2(rect.left() + VALUE_INSET, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            t.color.text,
        );
    paint_select_chevron(
        painter,
        egui::pos2(rect.right() - 11.0, rect.center().y),
        t.color.text_dim,
    );
    theme::paint_focus_ring_outset(ui, &response, rect);

    let popup_id = ui.make_persistent_id(("rspice.select_panel", id_salt));
    let shown = panel_under(ui, &response, popup_id, selected, span, add);
    (response, shown)
}

/// What a [`condition_panel`] answered this frame.
pub struct ConditionPanel<R> {
    /// The mark that clears the condition was pressed.
    pub cleared: bool,
    /// What the panel's contents returned, while it is open.
    pub shown: Option<R>,
}

/// A filter whose condition is set in a panel of its own: a well as wide as
/// its words, which says `name` while no condition is set, and the
/// condition in its place once one is, with the mark that clears it where
/// the chevron stood. A press on the well opens the panel, `width` wide,
/// which holds whatever `add` draws; `add` is told when the panel has just
/// opened, to give its first field the keyboard.
pub fn condition_panel<R>(
    ui: &mut Ui,
    id_salt: &str,
    name: &str,
    condition: Option<&str>,
    width: f32,
    add: impl FnOnce(&mut Ui, bool) -> R,
) -> ConditionPanel<R> {
    let t = Tokens::get(ui.ctx());
    let font = theme::field_sans();
    let words = condition.unwrap_or(name);
    // A condition too long for the room left on its line ends in an
    // ellipsis and keeps its clear mark; the well is never narrower than
    // it stands unset. On a page bar the filter gives up its width first.
    let whole = value_width(ui, words, &font);
    let well_width = whole.min(ui.available_width().max(value_width(ui, name, &font)));
    super::page_bar::page_bar_short_by(ui, whole - well_width);
    let words = if well_width < whole {
        let room = well_width - VALUE_INSET - CHEVRON_ROOM;
        crate::panels::elide_text(ui, words, &font, room)
    } else {
        words.to_owned()
    };
    let size = vec2(well_width, super::control_height(ui));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::ComboBox, ui.is_enabled(), name));
    let hover =
        ui.ctx()
            .animate_bool_with_time(response.id, response.hovered(), ui.style().animation_time);
    let painter = ui.painter();
    // One that is set stands out from the wells beside it as one under the
    // pointer does.
    paint_well(
        painter,
        &t,
        rect,
        if condition.is_some() { 1.0 } else { hover },
    );
    painter.text(
        egui::pos2(rect.left() + VALUE_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        words,
        font,
        t.color.text,
    );
    let mark = egui::pos2(rect.right() - 12.0, rect.center().y);
    let cleared = if condition.is_some() {
        let id = response.id.with("clear");
        super::filter_clear::clear_mark(ui, id, mark, &format!("Clear {name}"))
    } else {
        paint_select_chevron(painter, mark, t.color.text_dim);
        false
    };
    theme::paint_focus_ring_outset(ui, &response, rect);
    let popup_id = ui.make_persistent_id(("rspice.condition_panel", id_salt));
    let opened = response.clicked() && !egui::Popup::is_id_open(ui.ctx(), popup_id);
    let span = |_: &Ui| egui::Rangef::new(rect.left(), rect.left() + width);
    let value = condition.unwrap_or_default();
    let shown = panel_under(ui, &response, popup_id, value, span, |ui, _| {
        add(ui, opened)
    });
    ConditionPanel { cleared, shown }
}

/// The panel `popup_id` names, which a press on `well` opens and closes,
/// while it is open: across what `span` answers, and above the well when
/// there is more room there. `value` is what the well says.
fn panel_under<R>(
    ui: &Ui,
    well: &egui::Response,
    popup_id: Id,
    value: &str,
    span: impl FnOnce(&Ui) -> egui::Rangef,
    add: impl FnOnce(&mut Ui, f32) -> R,
) -> Option<R> {
    let rect = well.rect;
    if well.clicked() {
        egui::Popup::toggle_id(ui.ctx(), popup_id);
    }
    let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    ui.ctx().accesskit_node_builder(well.id, |node| {
        node.set_value(value);
        node.set_expanded(open);
    });
    if !open {
        return None;
    }
    let span = span(ui);
    let screen = ui.ctx().content_rect();
    let above = rect.top() - screen.top();
    let below = screen.bottom() - rect.bottom();
    let (align, room) = if above > below {
        (egui::RectAlign::TOP_START, above)
    } else {
        (egui::RectAlign::BOTTOM_START, below)
    };
    let room = (room - PANEL_POPUP_MARGIN).max(super::control_height(ui));
    let anchor = egui::Rect::from_x_y_ranges(span, rect.y_range());
    let shown = egui::Popup::new(popup_id, ui.ctx().clone(), anchor, ui.layer_id())
        .open_memory(None)
        .layout(egui::Layout::top_down_justified(egui::Align::LEFT))
        .align(align)
        // A form row's gap from the well it opens from: nothing touches.
        .gap(crate::tokens::FORM_ROW_GAP)
        .width(span.span())
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(span.span());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui, room)
        });
    shown.map(|shown| shown.inner)
}

// The caller independently supplies the control identity, content, style,
// width, unavailable choices and the list's closing switch. Keep the existing
// rendering contract.
#[expect(clippy::too_many_arguments)]
fn select_with_font(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
    value_font: egui::FontId,
    compact: bool,
    disabled: &[(usize, &'static str)],
    details: &[String],
    switch: Option<SelectSwitch<'_>>,
    muted: bool,
) -> (SelectOutput, bool) {
    select_with_look(
        ui,
        id_salt,
        accessible_label,
        selected,
        options,
        width,
        value_font,
        compact,
        disabled,
        details,
        switch,
        muted,
        Well::Field,
    )
}

/// [`select_with_font`], its well as `well` says.
#[expect(clippy::too_many_arguments)]
fn select_with_look(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    width: f32,
    value_font: egui::FontId,
    compact: bool,
    disabled: &[(usize, &'static str)],
    details: &[String],
    switch: Option<SelectSwitch<'_>>,
    muted: bool,
    well: Well,
) -> (SelectOutput, bool) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let ink = if muted { c.text_faint } else { c.text };

    // In a row that has run short of room the well gives up what its value
    // does not need; its list keeps the width it was given.
    let list_width = width;
    let width = squeezed(ui, width, selected, &value_font);
    let width = width.max(if t.metrics.ctl_h >= 44.0 { 44.0 } else { 0.0 });
    let height = if compact {
        super::compact_height(&t.metrics)
    } else {
        super::control_height(ui)
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    response.widget_info(|| {
        WidgetInfo::labeled(WidgetType::ComboBox, ui.is_enabled(), accessible_label)
    });
    let hover =
        ui.ctx()
            .animate_bool_with_time(response.id, response.hovered(), ui.style().animation_time);
    let value_room = (rect.width() - VALUE_INSET - CHEVRON_ROOM).max(1.0);
    let selected_detail = options
        .iter()
        .position(|option| option == selected)
        .and_then(|index| details.get(index))
        .filter(|_| well != Well::NameAlone);
    let column = match selected_detail {
        Some(_) => detail_column(ui, options, details, &value_font, value_room),
        None => 0.0,
    };
    let selected_detail = fitting_detail(
        ui,
        selected,
        selected_detail,
        &value_font,
        value_room,
        column,
    );
    // A value wider than the well is shortened and named whole on hover: cut
    // at the chevron, it read as complete.
    let shown = fitted_value(
        ui,
        well,
        selected,
        &value_font,
        ink,
        selected_detail.map_or(value_room, |(_, left)| left - DETAIL_GAP),
    );
    let response = if shown == selected {
        response
    } else {
        response.on_hover_text(selected)
    };
    let painter = ui.painter();
    if well == Well::Flat {
        if hover > 0.0 {
            painter.rect_filled(rect, t.radius, c.bg_hover.gamma_multiply(hover));
        }
    } else {
        paint_well(painter, &t, rect, hover);
    }
    if let Some((detail, left)) = selected_detail {
        painter.text(
            egui::pos2(rect.left() + VALUE_INSET + left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            detail,
            value_font.clone(),
            c.text_dim,
        );
    }
    painter
        .with_clip_rect(egui::Rect::from_min_max(
            rect.left_top(),
            egui::pos2(
                (rect.right() - CHEVRON_ROOM).max(rect.left()),
                rect.bottom(),
            ),
        ))
        .text(
            egui::pos2(rect.left() + VALUE_INSET, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            value_font.clone(),
            ink,
        );
    paint_select_chevron(
        painter,
        egui::pos2(rect.right() - 11.0, rect.center().y),
        c.text_dim,
    );
    theme::paint_focus_ring_outset(ui, &response, rect);

    let popup_id = ui.make_persistent_id(("rspice.select", id_salt));
    // egui keeps one popup open at a time, so a select inside a panel that is
    // itself one (an anchored panel) keeps whether its list is open itself:
    // opened through egui's memory, the list would close the panel.
    let nested = nested_in_popup(ui);
    let own_open = popup_id.with("open");
    let mut nested_open =
        nested && ui.data(|data| data.get_temp::<bool>(own_open).unwrap_or(false));
    if response.clicked() {
        if nested {
            nested_open = !nested_open;
        } else {
            egui::Popup::toggle_id(ui.ctx(), popup_id);
        }
    }

    let mut picked = keyboard_selection(ui, &response, popup_id, selected, options, disabled);
    let mut switched = false;
    let popup_open = if nested {
        nested_open
    } else {
        egui::Popup::is_id_open(ui.ctx(), popup_id)
    };
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_value(selected);
        node.set_expanded(popup_open);
    });
    // Escape closes such a list alone, not the panel it opened in.
    if nested_open
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        nested_open = false;
    }
    // Spelled out rather than left on `popup_below_widget`, which egui 0.34
    // deprecated: this is that helper's body verbatim -- justified top-down
    // layout, memory-tracked open state, bottom-start alignment, and the
    // trigger's own width -- so the drop-down keeps its exact geometry.
    let popup = egui::Popup::from_response(&response).id(popup_id);
    let popup = if nested {
        popup.open_bool(&mut nested_open)
    } else {
        popup.open_memory(None)
    };
    // As wide as the trigger, and wider where a choice needs it: a choice cut
    // short is told from another only by opening its hover.
    let list_width = list_width.max(response.rect.width());
    let list_width = if popup_open {
        let widest = if well == Well::NameAlone {
            widest_detailed(ui, options, details, &value_font)
        } else {
            widest_option(ui, options, &value_font)
        };
        let whole = widest + 2.0 * VALUE_INSET;
        list_width.max(whole.min(LIST_MAX_WIDTH))
    } else {
        list_width
    };
    popup
        .layout(egui::Layout::top_down_justified(egui::Align::LEFT))
        .align(egui::RectAlign::BOTTOM_START)
        .width(list_width)
        // A list with a switch stays open while the switch is flipped, so a
        // pick closes it by hand below.
        .close_behavior(if switch.is_some() {
            egui::PopupCloseBehavior::CloseOnClickOutside
        } else {
            egui::PopupCloseBehavior::CloseOnClick
        })
        .style(super::menu_style)
        .show(|ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_width(list_width);
            ui.spacing_mut().item_spacing.y = 0.0;
            if let Some(index) = option_list(
                ui,
                id_salt,
                accessible_label,
                selected,
                options,
                disabled,
                details,
                &value_font,
                well,
            ) {
                picked = Some(index);
            }
            if let Some(switch) = switch {
                // Under a rule and outside the scrolling choices, so it is at
                // the list's foot however long the list is.
                let rule = ui
                    .painter()
                    .round_to_pixel_center(ui.cursor().top() + MENU_SEPARATOR_HEIGHT * 0.5);
                ui.add_space(MENU_SEPARATOR_HEIGHT);
                ui.painter()
                    .hline(ui.max_rect().x_range(), rule, Stroke::new(1.0, c.border));
                let row_height = crate::tokens::MENU_ROW_HEIGHT;
                let mut on = switch.on;
                let flipped = ui
                    .allocate_ui_with_layout(
                        vec2(ui.available_width(), row_height),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add_space(VALUE_INSET);
                            // In the list's own type and ink: a muted label
                            // beside an empty box reads as unavailable.
                            let label = egui::RichText::new(switch.label)
                                .font(value_font.clone())
                                .color(c.text);
                            ui.checkbox(&mut on, label).changed()
                        },
                    )
                    .inner;
                switched |= flipped;
            }
        });
    if picked.is_some() && switch.is_some() {
        if nested {
            nested_open = false;
        } else {
            egui::Popup::close_id(ui.ctx(), popup_id);
        }
    }
    if nested {
        ui.data_mut(|data| data.insert_temp(own_open, nested_open));
        // While the list shows it is the panel's open sub-menu, so a press in
        // it is not a press outside the panel; the frame a pick closes it
        // still counts, as the pick is that press.
        egui::containers::menu::MenuState::from_ui(ui, |state, _| {
            if popup_open {
                state.open_item = Some(popup_id);
            } else if state.open_item == Some(popup_id) {
                state.open_item = None;
            }
        });
    }
    (SelectOutput { picked, response }, switched)
}

/// Whether `ui` is inside a popup or a menu: a panel egui holds as its one
/// open popup.
fn nested_in_popup(ui: &Ui) -> bool {
    ui.stack().contained_in(egui::UiKind::Popup) || ui.stack().contained_in(egui::UiKind::Menu)
}

/// The list a select opens: one row per option, the current one in the
/// accent and an unavailable one faint with its reason on hover, scrolling
/// once it holds more than [`SELECT_VISIBLE_OPTIONS`]. Returns the option
/// clicked this frame. A row's detail stands dim at its end while the row
/// holds it and the option whole.
// The select hands its list each thing the caller supplied it: identity,
// choices, unavailable ones, details and face.
#[expect(clippy::too_many_arguments)]
fn option_list(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    selected: &str,
    options: &[String],
    disabled: &[(usize, &'static str)],
    details: &[String],
    value_font: &egui::FontId,
    well: Well,
) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let mut picked = None;
    // A long list scrolls inside the drop-down rather than running
    // the drop-down off the screen; a short one is laid out as is.
    let option_row = crate::tokens::MENU_ROW_HEIGHT;
    let listed = options.len() as f32 * option_row;
    let room = option_row * SELECT_VISIBLE_OPTIONS as f32;
    let listbox = super::menu_scroll_area(listed, room)
        .id_salt(("rspice.select.options", id_salt))
        .show(ui, |ui| {
            ui.scope(|ui| {
                let mut column = None;
                for (index, option) in options.iter().enumerate() {
                    let is_current = option == selected;
                    let unavailable = disabled
                        .iter()
                        .find_map(|(candidate, reason)| (*candidate == index).then_some(*reason));
                    // A coarse pointer's option is a finger's target.
                    let option_height = crate::tokens::MENU_ROW_HEIGHT;
                    let (row, row_response) = ui.allocate_exact_size(
                        vec2(ui.available_width(), option_height),
                        if unavailable.is_some() {
                            Sense::hover()
                        } else {
                            Sense::click()
                        },
                    );
                    let room = (row.width() - 2.0 * VALUE_INSET).max(1.0);
                    let column = *column.get_or_insert_with(|| {
                        detail_column(ui, options, details, value_font, room)
                    });
                    let detail =
                        fitting_detail(ui, option, details.get(index), value_font, room, column);
                    let shown = fitted_value(
                        ui,
                        well,
                        option,
                        value_font,
                        c.text,
                        detail.map_or(room, |(_, left)| left - DETAIL_GAP),
                    );
                    let row_response = if let Some(reason) = unavailable {
                        row_response.on_hover_text(reason)
                    } else if shown != *option {
                        row_response.on_hover_text(option)
                    } else {
                        row_response
                    };
                    row_response.widget_info(|| {
                        WidgetInfo::selected(
                            WidgetType::SelectableLabel,
                            ui.is_enabled() && unavailable.is_none(),
                            is_current,
                            option,
                        )
                    });
                    ui.ctx().accesskit_node_builder(row_response.id, |node| {
                        node.set_role(egui::accesskit::Role::ListBoxOption);
                        node.set_selected(is_current);
                        if let Some(detail) = details.get(index).filter(|detail| !detail.is_empty())
                        {
                            node.set_description(detail.as_str());
                        }
                    });
                    let painter = ui.painter();
                    if row_response.hovered() {
                        painter.rect_filled(row, t.radius, c.bg_hover);
                    }
                    if let Some((detail, left)) = detail {
                        painter.text(
                            egui::pos2(row.left() + VALUE_INSET + left, row.center().y),
                            egui::Align2::LEFT_CENTER,
                            detail,
                            value_font.clone(),
                            if unavailable.is_some() {
                                c.text_faint
                            } else {
                                c.text_dim
                            },
                        );
                    }
                    painter.text(
                        egui::pos2(row.left() + VALUE_INSET, row.center().y),
                        egui::Align2::LEFT_CENTER,
                        shown,
                        value_font.clone(),
                        if unavailable.is_some() {
                            c.text_faint
                        } else if is_current {
                            c.accent
                        } else {
                            c.text
                        },
                    );
                    theme::paint_focus_ring(ui, &row_response, row);
                    if unavailable.is_none()
                        && row_response
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                    {
                        picked = Some(index);
                    }
                }
            })
        })
        .inner;
    ui.ctx()
        .accesskit_node_builder(listbox.response.id, |node| {
            node.set_role(egui::accesskit::Role::ListBox);
            node.set_label(accessible_label);
        });
    picked
}

/// `detail` with the room it takes at the end of a row `room` wide, when the
/// row holds it beside the whole of `name`; `None` when there is no detail or
/// the name needs the room.
fn fitting_detail<'a>(
    ui: &Ui,
    name: &str,
    detail: Option<&'a String>,
    font: &egui::FontId,
    room: f32,
    column: f32,
) -> Option<(&'a str, f32)> {
    let detail = detail.filter(|detail| !detail.is_empty())?;
    let width = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    let left = column.max(width(name) + DETAIL_GAP);
    let left = left.min(room - width(detail));
    (width(name) + DETAIL_GAP <= left).then_some((detail.as_str(), left))
}

fn keyboard_selection(
    ui: &Ui,
    response: &egui::Response,
    state_id: Id,
    selected: &str,
    options: &[String],
    disabled: &[(usize, &'static str)],
) -> Option<usize> {
    if !response.has_focus() || options.is_empty() {
        return None;
    }
    let current = options.iter().position(|option| option == selected);
    let steps = [
        (egui::Key::ArrowDown, OptionStep::Down),
        (egui::Key::ArrowUp, OptionStep::Up),
        (egui::Key::Home, OptionStep::Home),
        (egui::Key::End, OptionStep::End),
        (egui::Key::PageDown, OptionStep::PageDown),
        (egui::Key::PageUp, OptionStep::PageUp),
    ];
    if let Some((_, step)) = steps
        .into_iter()
        .find(|(key, _)| ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, *key)))
    {
        ui.data_mut(|data| data.remove::<TypeAhead>(state_id));
        return stepped_option(options.len(), current, step, disabled);
    }

    let (typed, now) = ui.input(|input| {
        let typed = input
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        (typed, input.time)
    });
    let typed = typed.trim();
    if typed.is_empty() || typed.chars().any(char::is_control) {
        return None;
    }

    let available = (0..options.len())
        .filter(|index| option_is_available(*index, disabled))
        .collect::<Vec<_>>();
    ui.data_mut(|data| {
        data.get_temp_mut_or_default::<TypeAhead>(state_id).find(
            typed,
            now,
            &available,
            current,
            |index| options[index].to_lowercase(),
        )
    })
    .filter(|index| Some(*index) != current)
}

fn option_is_available(index: usize, disabled: &[(usize, &'static str)]) -> bool {
    !disabled.iter().any(|(candidate, _)| *candidate == index)
}

/// A key that moves the choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionStep {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

/// The available choice a step from `current` lands on. With nothing chosen
/// every step but End lands on the first.
fn stepped_option(
    len: usize,
    current: Option<usize>,
    step: OptionStep,
    disabled: &[(usize, &'static str)],
) -> Option<usize> {
    let available = |index: &usize| option_is_available(*index, disabled);
    match (step, current) {
        (OptionStep::End, _) => (0..len).rev().find(available),
        (OptionStep::Home, _) | (_, None) => (0..len).find(available),
        (OptionStep::Down, Some(current)) => (current + 1..len).find(available),
        (OptionStep::Up, Some(current)) => (0..current).rev().find(available),
        (OptionStep::PageDown, Some(current)) => {
            let target = (current + 10).min(len.saturating_sub(1));
            (target..len)
                .find(available)
                .or_else(|| (current + 1..target).rev().find(available))
        }
        (OptionStep::PageUp, Some(current)) => {
            let target = current.saturating_sub(10);
            (0..=target)
                .rev()
                .find(available)
                .or_else(|| (target + 1..current).find(available))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;

    fn options() -> Vec<String> {
        ["Browser", "Comfortable", "Compact", "System"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// A long list scrolls inside its drop-down: the drop-down never grows
    /// past twelve options, so it cannot run off the screen.
    #[test]
    fn a_long_list_scrolls_inside_its_drop_down() {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        let options = (0..40)
            .map(|index| format!("Option {index}"))
            .collect::<Vec<_>>();
        let mut popup = None;
        for _ in 0..3 {
            let _ = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(800.0, 2000.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let id = ui.make_persistent_id(("rspice.select", "long"));
                    egui::Popup::open_id(ui.ctx(), id);
                    popup = Some(id);
                    let _ = select(ui, "long", "Long", "Option 0", &options, 200.0);
                },
            );
        }
        let rect = ctx
            .memory(|memory| memory.area_rect(popup.expect("the frame ran")))
            .expect("the drop-down is shown");
        let row = crate::tokens::MENU_ROW_HEIGHT;
        assert!(
            rect.height() <= row * (SELECT_VISIBLE_OPTIONS as f32 + 1.0),
            "the drop-down is {} tall for {} options",
            rect.height(),
            options.len()
        );
    }

    /// A focused drop-down that shows `selected`, and what each of `keys`
    /// picks from it, one a pass; a pick is what it shows from then on.
    fn picked(
        selected: &str,
        disabled: &[(usize, &'static str)],
        keys: Vec<egui::Event>,
    ) -> Vec<Option<usize>> {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        let options = options();
        let mut selected = selected.to_owned();
        let mut picks = Vec::new();
        for (pass, events) in std::iter::once(Vec::new())
            .chain(keys.into_iter().map(|key| vec![key]))
            .enumerate()
        {
            let mut pick = None;
            let _ = ctx.run_headless(
                egui::RawInput {
                    time: Some(pass as f64 * 0.1),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let response = select_with_disabled_response(
                        ui, "short", "Short", &selected, &options, disabled, 200.0,
                    );
                    response.response.request_focus();
                    pick = pick.or(response.picked);
                },
            );
            if let Some(index) = pick {
                selected.clone_from(&options[index]);
            }
            if pass > 0 {
                picks.push(pick);
            }
        }
        picks
    }

    fn letter(text: &str) -> egui::Event {
        egui::Event::Text(text.to_owned())
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn a_letter_outside_ascii_typed_on_a_drop_down_picks_nothing_it_does_not_start() {
        assert_eq!(
            picked("Browser", &[], vec![letter("é"), letter("é"), letter("ж")]),
            [None, None, None]
        );
    }

    #[test]
    fn letters_typed_on_a_drop_down_cycle_or_refine_the_choice() {
        let c = || letter("c");
        assert_eq!(
            picked("System", &[], vec![c(), c(), c()]),
            [Some(1), Some(2), Some(1)]
        );
        let refined = ["c", "o", "m", "p"].map(letter).to_vec();
        assert_eq!(
            picked("Mixed", &[], refined),
            [Some(1), None, None, Some(2)]
        );
        assert_eq!(picked("Mixed", &[(1, "off")], vec![c()]), [Some(2)]);
    }

    #[test]
    fn steps_start_at_the_first_choice_when_none_is_chosen() {
        for start in [egui::Key::ArrowDown, egui::Key::ArrowUp] {
            assert_eq!(picked("Mixed", &[], vec![key(start)]), [Some(0)]);
        }
        let disabled = [(1, "requires retained evidence")];
        assert_eq!(
            picked(
                "Browser",
                &disabled,
                vec![key(egui::Key::ArrowDown), key(egui::Key::ArrowUp)]
            ),
            [Some(2), Some(0)]
        );
    }
}
