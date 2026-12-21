//! An ordered list of short names, one chip each: a view search order, a
//! stop list. Each chip moves earlier or later or is removed, and a trailing
//! dropdown adds a name from the ones offered.
//!
//! Every control is its own focusable button, so the list is operable from
//! the keyboard the way any row of buttons is: Tab walks the controls and
//! Enter or Space presses one.

use egui::{Rect, Sense, Stroke, Ui, WidgetInfo, WidgetType, pos2, vec2};

use crate::icons::Icon;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// Width of one chip control: the earlier, later and remove buttons.
const CONTROL_W: f32 = 16.0;
const CHIP_PAD_X: f32 = 7.0;
const ADD_WIDTH: f32 = 86.0;
/// The gap between a numbered chip's place and its name.
const ORDINAL_GAP: f32 = 5.0;

/// What the reader did to the list this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderedChipsEdit {
    MoveEarlier(usize),
    MoveLater(usize),
    Remove(usize),
    Add(String),
}

impl OrderedChipsEdit {
    /// Apply the edit to `values`. Returns whether the list changed; an
    /// edit for an index the list no longer has, or a name it already
    /// holds, changes nothing.
    pub fn apply(&self, values: &mut Vec<String>) -> bool {
        match self {
            Self::MoveEarlier(index) if *index > 0 && *index < values.len() => {
                values.swap(*index - 1, *index);
                true
            }
            Self::MoveLater(index) if index + 1 < values.len() => {
                values.swap(*index, *index + 1);
                true
            }
            Self::Remove(index) if *index < values.len() => {
                values.remove(*index);
                true
            }
            Self::Add(name)
                if !name.is_empty()
                    && !values
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(name)) =>
            {
                values.push(name.clone());
                true
            }
            _ => false,
        }
    }
}

/// The chips for `values`, in order, then "+ `add_label`" offering
/// `addable`. With `enabled` false the chips are read-only facts and no
/// control is drawn.
pub fn ordered_chips(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    add_label: &str,
    values: &[String],
    addable: &[String],
    enabled: bool,
) -> Option<OrderedChipsEdit> {
    chip_list(
        ui,
        ChipList {
            id_salt,
            accessible_label,
            add_label,
            values,
            addable,
            enabled,
            keep_one: false,
            numbered: false,
            lead: None,
        },
    )
}

/// [`ordered_chips`] for a list that may never be empty: while it holds one
/// name, that chip offers no Remove.
pub fn required_ordered_chips(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    add_label: &str,
    values: &[String],
    addable: &[String],
    enabled: bool,
) -> Option<OrderedChipsEdit> {
    chip_list(
        ui,
        ChipList {
            id_salt,
            accessible_label,
            add_label,
            values,
            addable,
            enabled,
            keep_one: true,
            numbered: false,
            lead: None,
        },
    )
}

/// A search order: [`required_ordered_chips`] with each chip's place in the
/// order before its name, so the order reads at a glance. `lead`, when
/// given, stands first, in words in the secondary tone, for what the order
/// tries before its names (the instance's own view); it is not one of the
/// values and has no controls.
#[expect(clippy::too_many_arguments)]
pub fn search_order_chips(
    ui: &mut Ui,
    id_salt: &str,
    accessible_label: &str,
    add_label: &str,
    lead: Option<&str>,
    values: &[String],
    addable: &[String],
    enabled: bool,
) -> Option<OrderedChipsEdit> {
    chip_list(
        ui,
        ChipList {
            id_salt,
            accessible_label,
            add_label,
            values,
            addable,
            enabled,
            keep_one: true,
            numbered: true,
            lead,
        },
    )
}

/// How wide [`search_order_chips`] draws on one line.
pub fn search_order_chips_width(
    ui: &Ui,
    lead: Option<&str>,
    values: &[String],
    addable: bool,
    enabled: bool,
) -> f32 {
    let t = Tokens::get(ui.ctx());
    let controls = enabled.then_some(values.len() > 1);
    let first = usize::from(lead.is_some());
    let lead_width = lead.map(|lead| {
        let words = ui
            .painter()
            .layout_no_wrap(lead.to_owned(), lead_font(), t.color.text)
            .size()
            .x;
        chip_width(&t, words + ordinal_room(ui, 1), None)
    });
    let widths = lead_width
        .into_iter()
        .chain(values.iter().enumerate().map(|(index, value)| {
            let words = ui
                .painter()
                .layout_no_wrap(value.clone(), name_font(), t.color.text)
                .size()
                .x;
            chip_width(&t, words + ordinal_room(ui, first + index + 1), controls)
        }))
        .chain((enabled && addable).then_some(ADD_WIDTH))
        .collect::<Vec<_>>();
    widths.iter().sum::<f32>() + tokens::SP_3 * widths.len().saturating_sub(1) as f32
}

/// The face a chip's name is set in.
fn name_font() -> egui::FontId {
    theme::mono(tokens::FS_0, FontWeight::Regular)
}

/// The face a lead chip's words are set in: words, not a name.
fn lead_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

/// The room a chip's place in the order takes before its name.
fn ordinal_room(ui: &Ui, place: usize) -> f32 {
    ui.painter()
        .layout_no_wrap(place.to_string(), name_font(), egui::Color32::WHITE)
        .size()
        .x
        + ORDINAL_GAP
}

struct ChipList<'a> {
    id_salt: &'a str,
    accessible_label: &'a str,
    add_label: &'a str,
    values: &'a [String],
    addable: &'a [String],
    enabled: bool,
    keep_one: bool,
    /// Each chip shows its place in the order before its name.
    numbered: bool,
    /// Words standing first for what the order tries before its names.
    lead: Option<&'a str>,
}

fn chip_list(ui: &mut Ui, list: ChipList<'_>) -> Option<OrderedChipsEdit> {
    let ChipList {
        id_salt,
        accessible_label,
        add_label,
        values,
        addable,
        enabled,
        keep_one,
        numbered,
        lead,
    } = list;
    let removable = !(keep_one && values.len() == 1);
    let id = ui.id().with(("ordered-chips", id_salt));
    let mut edit = None;
    let first = usize::from(lead.is_some());
    ui.horizontal_wrapped(|ui| {
        // The chips and the add dropdown stand apart by the kit's control
        // gap, as any controls on a row do.
        ui.spacing_mut().item_spacing = vec2(tokens::SP_3, 4.0);
        if let Some(lead) = lead {
            let _ = chip(
                ui,
                id.with("lead"),
                accessible_label,
                (0, values.len()),
                lead,
                None,
                Face::Lead,
            );
        }
        for (index, value) in values.iter().enumerate() {
            let face = if numbered {
                Face::Numbered(first + index + 1)
            } else {
                Face::Name
            };
            if let Some(chosen) = chip(
                ui,
                id.with(index),
                accessible_label,
                (index, values.len()),
                value,
                enabled.then_some(removable),
                face,
            ) {
                edit = Some(chosen);
            }
        }
        if enabled && !addable.is_empty() {
            // A control on a line of chips is a compact one in the chips'
            // face: the line keeps one height and one size of type.
            let width = ADD_WIDTH.min(ui.available_width().max(60.0));
            if let Some(picked) = crate::widgets::compact_select_mono_with_response(
                ui,
                &format!("{id_salt}.add"),
                &format!("Add to {accessible_label}"),
                &format!("+ {add_label}"),
                addable,
                width,
            )
            .picked
            {
                edit = Some(OrderedChipsEdit::Add(addable[picked].clone()));
            }
        }
    });
    edit
}

/// How wide [`ordered_chips`] draws `values` on one line, with its add
/// dropdown while `enabled` and something is `addable`: the room a layout
/// gives the list for it not to wrap. `keep_one` is as for
/// [`required_ordered_chips`].
pub fn ordered_chips_width(
    ui: &Ui,
    values: &[String],
    addable: bool,
    enabled: bool,
    keep_one: bool,
) -> f32 {
    let t = Tokens::get(ui.ctx());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let controls = enabled.then_some(!(keep_one && values.len() == 1));
    let widths = values
        .iter()
        .map(|value| {
            let words = ui
                .painter()
                .layout_no_wrap(value.clone(), font.clone(), t.color.text)
                .size()
                .x;
            chip_width(&t, words, controls)
        })
        .chain((enabled && addable).then_some(ADD_WIDTH))
        .collect::<Vec<_>>();
    widths.iter().sum::<f32>() + tokens::SP_3 * widths.len().saturating_sub(1) as f32
}

/// How many controls a chip carries: none while read-only, else earlier and
/// later, and remove where the chip may go.
fn control_count(controls: Option<bool>) -> f32 {
    match controls {
        None => 0.0,
        Some(true) => 3.0,
        Some(false) => 2.0,
    }
}

/// The width of one chip control and the chip's height. A finger gets a
/// target it can hit for each control, so a press meant for "later" never
/// lands on the "remove" beside it.
fn control_size(t: &Tokens) -> (f32, f32) {
    if t.metrics.is_touch() {
        (t.metrics.touch_target(), t.metrics.touch_target())
    } else {
        (CONTROL_W, 22.0)
    }
}

/// The width of a chip whose words are `words` wide.
fn chip_width(t: &Tokens, words: f32, controls: Option<bool>) -> f32 {
    let count = control_count(controls);
    let controls_width = if count > 0.0 {
        count * control_size(t).0 + 2.0
    } else {
        0.0
    };
    words + 2.0 * CHIP_PAD_X + controls_width
}

/// How a chip sets its words.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Face {
    /// A name.
    Name,
    /// A name after its place in the order.
    Numbered(usize),
    /// Words standing first in a search order, in the secondary tone.
    Lead,
}

/// One chip. `controls` is `None` for a read-only chip, otherwise whether it
/// offers Remove.
fn chip(
    ui: &mut Ui,
    id: egui::Id,
    list: &str,
    (index, count): (usize, usize),
    value: &str,
    controls: Option<bool>,
    face: Face,
) -> Option<OrderedChipsEdit> {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let (font, ink) = match face {
        Face::Lead => (lead_font(), c.text_dim),
        Face::Name | Face::Numbered(_) => (name_font(), c.text),
    };
    let galley = ui.painter().layout_no_wrap(value.to_owned(), font, ink);
    let place = match face {
        Face::Numbered(place) => Some(place),
        Face::Lead => Some(1),
        Face::Name => None,
    };
    let ordinal = place.map(|place| {
        ui.painter()
            .layout_no_wrap(place.to_string(), name_font(), c.text_faint)
    });
    let ordinal_w = ordinal
        .as_ref()
        .map_or(0.0, |ordinal| ordinal.size().x + ORDINAL_GAP);
    let control_count = control_count(controls);
    let (control_w, height) = control_size(&t);
    let size = vec2(
        chip_width(&t, galley.size().x + ordinal_w, controls),
        height,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Label,
            ui.is_enabled(),
            format!("{list} {}: {value}", place.unwrap_or(index + 1)),
        )
    });
    if !ui.is_rect_visible(rect) {
        return None;
    }
    ui.painter().rect(
        rect,
        t.radius,
        c.bg_panel_2,
        Stroke::new(1.0, c.border),
        egui::StrokeKind::Inside,
    );
    if let Some(ordinal) = ordinal {
        ui.painter().galley(
            pos2(
                rect.left() + CHIP_PAD_X,
                rect.center().y - ordinal.size().y * 0.5,
            ),
            ordinal,
            c.text_faint,
        );
    }
    ui.painter().galley(
        pos2(
            rect.left() + CHIP_PAD_X + ordinal_w,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        ink,
    );
    let removable = controls?;
    let mut left = rect.right() - CHIP_PAD_X * 0.5 - control_count * control_w;
    let mut edit = None;
    let offered = [
        (
            Icon::ChevronLeft,
            "earlier",
            index > 0,
            OrderedChipsEdit::MoveEarlier(index),
        ),
        (
            Icon::ChevronRight,
            "later",
            index + 1 < count,
            OrderedChipsEdit::MoveLater(index),
        ),
        (Icon::Close, "remove", true, OrderedChipsEdit::Remove(index)),
    ];
    for (icon, verb, available, chosen) in offered
        .into_iter()
        .filter(|(_, verb, _, _)| removable || *verb != "remove")
    {
        let control = Rect::from_min_size(pos2(left, rect.top()), vec2(control_w, rect.height()));
        left += control_w;
        let label = if verb == "remove" {
            format!("Remove {value} from {list}")
        } else {
            format!("Move {value} {verb} in {list}")
        };
        let response = ui.interact(
            control,
            id.with(verb),
            if available {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, available, &label));
        if available && response.hovered() {
            ui.painter()
                .rect_filled(control.shrink(2.0), t.radius, c.bg_hover);
        }
        icon.paint(
            ui.painter(),
            Rect::from_center_size(control.center(), vec2(11.0, 11.0)),
            if !available {
                c.text_faint.gamma_multiply(0.5)
            } else if response.hovered() || response.has_focus() {
                c.text
            } else {
                c.text_dim
            },
        );
        if available {
            theme::paint_focus_ring(ui, &response, control);
            if response.clicked() {
                edit = Some(chosen);
            }
            response.on_hover_text(label);
        }
    }
    edit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn edits_reorder_remove_and_add_without_duplicates() {
        let mut values = names(&["schematic", "extracted", "spice"]);
        assert!(OrderedChipsEdit::MoveLater(0).apply(&mut values));
        assert_eq!(values, names(&["extracted", "schematic", "spice"]));
        assert!(OrderedChipsEdit::MoveEarlier(2).apply(&mut values));
        assert_eq!(values, names(&["extracted", "spice", "schematic"]));
        assert!(OrderedChipsEdit::Remove(1).apply(&mut values));
        assert_eq!(values, names(&["extracted", "schematic"]));
        assert!(!OrderedChipsEdit::Add("Schematic".to_owned()).apply(&mut values));
        assert!(OrderedChipsEdit::Add("veriloga".to_owned()).apply(&mut values));
        assert_eq!(values, names(&["extracted", "schematic", "veriloga"]));
        for out_of_range in [
            OrderedChipsEdit::MoveEarlier(0),
            OrderedChipsEdit::MoveLater(2),
            OrderedChipsEdit::Remove(3),
        ] {
            assert!(!out_of_range.apply(&mut values), "{out_of_range:?}");
        }
    }

    #[test]
    fn every_control_is_a_named_button_and_read_only_chips_have_none() {
        let values = names(&["schematic", "spice"]);
        // The first chip cannot move earlier and the last cannot move later.
        for (enabled, expected_buttons) in [(true, 4), (false, 0)] {
            let ctx = egui::Context::default();
            crate::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let output = ctx.run_headless(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ordered_chips(ui, "views", "View list", "View", &values, &[], enabled);
                });
            });
            let nodes = output.platform_output.accesskit_update.unwrap().nodes;
            let buttons = nodes
                .iter()
                .filter(|(_, node)| {
                    node.role() == egui::accesskit::Role::Button && !node.is_disabled()
                })
                .count();
            assert_eq!(buttons, expected_buttons, "enabled = {enabled}");
            assert!(
                nodes
                    .iter()
                    .any(|(_, node)| node.value() == Some("View list 2: spice"))
            );
        }
    }

    /// A list that may never be empty offers no Remove on its only chip, and
    /// one on each chip while it holds more.
    #[test]
    fn a_required_list_offers_no_remove_on_its_last_chip() {
        for (values, removes) in [
            (names(&["schematic"]), 0),
            (names(&["schematic", "spice"]), 2),
        ] {
            let ctx = egui::Context::default();
            crate::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let output = ctx.run_headless(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    required_ordered_chips(ui, "views", "View list", "View", &values, &[], true);
                });
            });
            let nodes = output.platform_output.accesskit_update.unwrap().nodes;
            let offered = nodes
                .iter()
                .filter(|(_, node)| {
                    node.label()
                        .is_some_and(|label| label.starts_with("Remove "))
                })
                .count();
            assert_eq!(offered, removes, "{values:?}");
        }
    }
}
