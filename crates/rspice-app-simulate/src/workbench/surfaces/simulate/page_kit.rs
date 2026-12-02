//! Shared pieces for the Simulation Studio setup pages.
//!
//! Every setup page is a kit table, or a form over kit tables, flush to the
//! surface under Simulate's bar. What the pages and their forms still share
//! lives here: the tone a status or a cell's words take, a line of prose in
//! the studio's own type, the empty line a table shows, the list of commands a
//! control pops up and the switch a form row holds.

use egui::{Align, Color32, Layout, Rect, Response, Sense, Ui, vec2};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Problem, paint_problem_mark};

use super::super::super::design_system::elide_text;

/// Horizontal padding inside a card.
pub(super) const CARD_PAD_X: f32 = 10.0;

/// What a card's status, or a single ledger cell, says beyond its words.
///
/// Text is neutral. The ink is one of the neutral ramp; a problem the reader
/// has to notice puts its mark in front of neutral text, and the mark is the
/// only colour. There is no success tone: success is the absence of a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The metadata register.
    Neutral,
    /// Secondary text: a label, a caption, prose beside a control. One step
    /// above [`Self::Neutral`], which is the metadata register.
    Dim,
    /// Primary text: the name a row exists to show.
    Text,
    /// Something to look at before relying on the result: a warning mark in
    /// front of neutral text.
    Warn,
    /// Something that stops the work: a failure mark in front of neutral text.
    Error,
    /// A failing verdict in a verdict column, painted in the error colour with
    /// no mark. Only the Specifications page's Result column is one.
    Fail,
}

/// Side of a problem mark set in front of a status or a cell, and the advance
/// from the mark's left edge to the text after it: read from the kit's own
/// row metrics.
use crate::ui::widgets::{PROBLEM_MARK_ADVANCE as MARK_ADVANCE, PROBLEM_MARK_SIDE as MARK_SIDE};

impl Tone {
    /// The colour the words are painted in.
    pub(super) fn color(self, ui: &Ui) -> Color32 {
        let c = Tokens::get(ui.ctx()).color;
        match self {
            Self::Neutral => c.text_faint,
            Self::Dim | Self::Warn | Self::Error => c.text_dim,
            Self::Text => c.text,
            Self::Fail => c.err,
        }
    }

    /// The mark in front of the words, when they state a problem.
    pub(super) fn problem(self) -> Option<Problem> {
        match self {
            Self::Warn => Some(Problem::Warning),
            Self::Error => Some(Problem::Failure),
            Self::Neutral | Self::Dim | Self::Text | Self::Fail => None,
        }
    }
}

/// One line of studio prose, in the studio's own type.
///
/// `ui.label` with a bare string or an unfonted `RichText` paints in egui's
/// default text style: 13 px of a family the theme assigns no weight to, which
/// is a step and a half above every caption beside it and a register the token
/// scale does not name, so a line drawn that way sits slightly larger than the
/// text beside it for no reason a reader could find.
///
/// Wrapped rather than elided: these are sentences, and half of one says less
/// than none. A problem sets its mark on the first line, in front of the words.
pub(crate) fn note_line(ui: &mut Ui, text: &str, tone: Tone) -> egui::Response {
    note_line_sensing(ui, text, tone, None)
}

/// The face and size a [`note_line`] is set in.
pub(super) fn note_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

fn note_line_sensing(ui: &mut Ui, text: &str, tone: Tone, sense: Option<Sense>) -> egui::Response {
    let font = note_font();
    let color = tone.color(ui);
    let mut label =
        egui::Label::new(egui::RichText::new(text).font(font.clone()).color(color)).wrap();
    if let Some(sense) = sense {
        label = label.sense(sense);
    }
    let response = match tone.problem() {
        None => ui.add(label),
        Some(problem) => {
            let line_height = ui
                .painter()
                .layout_no_wrap("M".to_owned(), font, color)
                .size()
                .y;
            let response = ui
                .horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = MARK_ADVANCE - MARK_SIDE;
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(MARK_SIDE, line_height), Sense::hover());
                    paint_problem_mark(
                        ui.painter(),
                        Rect::from_center_size(rect.center(), vec2(MARK_SIDE, MARK_SIDE)),
                        problem,
                    );
                    ui.add(label)
                })
                .inner;
            let announced = problem.announce(text);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
            });
            response
        }
    };
    // A line that takes a press is reached by Tab as well, so it shows where
    // the keyboard is the way the page's other controls do. A press never
    // frames it, only focus that Tab moved here.
    if sense.is_some() && theme::focus_is_visible(ui.ctx(), &response) {
        theme::paint_focus_ring(ui, &response, response.rect);
    }
    response
}

/// A card's closing prose. Explains a rule the controls above cannot state.
pub(super) fn card_note(ui: &mut Ui, text: &str) {
    let _ = card_prose(ui, text, true);
}

/// A table's empty state: one line where its rows would be, saying why there
/// are none. Returns its response, so the line can carry the rest on hover.
pub(super) fn card_empty(ui: &mut Ui, text: &str) -> egui::Response {
    card_prose(ui, text, false)
}

fn card_prose(ui: &mut Ui, text: &str, wrap: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: CARD_PAD_X as i8,
            right: CARD_PAD_X as i8,
            top: 8,
            bottom: 9,
        })
        .show(ui, |ui| {
            let label = egui::Label::new(
                egui::RichText::new(text)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_faint),
            );
            ui.add(if wrap { label.wrap() } else { label.truncate() })
        })
        .inner
}

/// Paint text clipped to a rect, eliding rather than overflowing its cell.
pub(super) fn paint_text(ui: &Ui, rect: Rect, text: &str, font: egui::FontId, color: Color32) {
    if !ui.is_rect_visible(rect) || rect.width() <= 0.0 {
        return;
    }
    let shown = elide_text(ui, text, &font, rect.width());
    ui.painter().text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        color,
    );
}

/// One choice in a [`command_popup`]: what it is called, what it is besides
/// its name, and why it cannot be taken. A disabled choice stays listed rather
/// than vanishing — the authored domain is the point, and a list that
/// silently shortens teaches nothing.
pub(super) struct PopupChoice {
    pub(super) label: String,
    /// Muted words after the name and a middle dot, such as where a library
    /// came from.
    pub(super) detail: Option<&'static str>,
    pub(super) unavailable: Option<&'static str>,
}

/// A design-system button that opens a list of named choices; returns the index
/// of the one taken.
///
/// egui's `menu_button` paints its own trigger in egui's default chrome and
/// fills the list with `ui.button`, so a card head using it would carry two
/// controls this workbench does not otherwise draw. The list geometry here is
/// the select's option list, which is the only drop-down these pages have.
///
/// A row is reachable from the keyboard, and taking one there does what taking
/// one with the pointer does. Only the available rows sense clicks, which is
/// also what makes them focusable, so tabbing walks the choices that can be
/// taken and skips the ones that state why they cannot. The explicit close is
/// the half egui does not do: a `CloseOnClick` popup is dismissed by a
/// *pointer* click and by nothing else, so without it Space or Enter on the
/// focused row would add the dimension and leave the list standing over the
/// page it had just changed.
pub(super) fn command_popup(
    ui: &mut Ui,
    id_salt: &str,
    button: crate::ui::widgets::Button<'_>,
    empty_note: &str,
    choices: &[PopupChoice],
) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let response = button.show(ui);
    let popup_id = ui.make_persistent_id(("rspice.command-popup", id_salt));
    if response.clicked() {
        egui::Popup::toggle_id(ui.ctx(), popup_id);
    }
    let mut picked = None;
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let measure = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), c.text)
            .size()
            .x
    };
    // A detail follows its name after a middle dot, as a table cell's suffix
    // does, so a list and the rows it adds read the same.
    let after = |detail: &str| format!(" \u{b7} {detail}");
    let widest = choices
        .iter()
        .map(|choice| {
            measure(&choice.label) + choice.detail.map_or(0.0, |detail| measure(&after(detail)))
        })
        .fold(response.rect.width(), f32::max)
        + 24.0;
    egui::Popup::from_response(&response)
        .id(popup_id)
        .open_memory(None)
        .layout(Layout::top_down_justified(Align::LEFT))
        .align(egui::RectAlign::BOTTOM_START)
        .width(widest)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(widest);
            ui.spacing_mut().item_spacing.y = 0.0;
            if choices.is_empty() {
                card_note(ui, empty_note);
                return;
            }
            // Long menus scroll within the host viewport.
            let height = t.metrics.menu_row_height();
            let listed = choices.len() as f32 * height;
            let room = (ui.ctx().content_rect().height() - 24.0).max(height);
            crate::ui::widgets::menu_scroll_area(listed, room)
                .id_salt(("command-options", id_salt))
                .show(ui, |ui| {
                    for (index, choice) in choices.iter().enumerate() {
                        let (row, row_response) = ui.allocate_exact_size(
                            vec2(ui.available_width(), height),
                            if choice.unavailable.is_some() {
                                Sense::hover()
                            } else {
                                Sense::click()
                            },
                        );
                        let row_response = match choice.unavailable {
                            Some(reason) => row_response.on_hover_text(reason),
                            None => row_response,
                        };
                        row_response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                ui.is_enabled() && choice.unavailable.is_none(),
                                &choice.label,
                            )
                        });
                        if row_response.hovered() {
                            ui.painter().rect_filled(row, t.radius, c.bg_hover);
                        }
                        let named = ui.painter().text(
                            egui::pos2(row.left() + 8.0, row.center().y),
                            egui::Align2::LEFT_CENTER,
                            &choice.label,
                            font.clone(),
                            if choice.unavailable.is_some() {
                                c.text_faint
                            } else {
                                c.text
                            },
                        );
                        if let Some(detail) = choice.detail {
                            ui.painter().text(
                                egui::pos2(named.right(), row.center().y),
                                egui::Align2::LEFT_CENTER,
                                after(detail),
                                font.clone(),
                                c.text_faint,
                            );
                        }
                        theme::paint_focus_ring(ui, &row_response, row);
                        if choice.unavailable.is_none()
                            && row_response
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                        {
                            picked = Some(index);
                        }
                    }
                });
        });
    if picked.is_some() {
        egui::Popup::close_id(ui.ctx(), popup_id);
    }
    picked
}

/// A bare on/off control for a cell whose row already names it.
///
/// The two tables that carry a boolean per row — the resolved point table's
/// include column and the variable importer's accept column — state the
/// subject in the cells beside the control, so a switch with a label of its
/// own would repeat what the row has already said. The same holds for a form
/// field, where the caption is painted above the cell the control fills.
///
/// It still has to *announce* one. A self-painted control publishes only what
/// it is given, and a column of controls that publish nothing is a column a
/// reader cannot tell apart — which is what twenty-seven nameless tick boxes
/// in the point table were. `name` is that announcement and there is no
/// spelling of this that omits it.
///
/// Returns the response so a caller can hang the row's own tooltip on it;
/// [`egui::Response::changed`] is set exactly when the reader moved the value.
pub(super) fn switch_cell(ui: &mut Ui, name: &str, value: &mut bool) -> Response {
    use super::ANALYSIS_SWITCH_WIDTH as SWITCH_W;

    let t = Tokens::get(ui.ctx());
    let (rect, mut response) =
        ui.allocate_exact_size(vec2(SWITCH_W, t.metrics.ctl_h), Sense::click());
    // The enabled bit is read once and carried into the paint, the toggle and
    // the announcement alike: a self-painted control gets none of egui's
    // disabled styling, and its response still reports clicks inside a
    // disabled `Ui`.
    let enabled = ui.is_enabled();
    if enabled && response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    super::paint_switch(
        ui,
        rect.center(),
        *value,
        enabled && response.hovered(),
        rect,
    );
    let announced = *value;
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, announced, name)
    });
    theme::paint_focus_ring(ui, &response, rect);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

#[cfg(test)]
mod tests {
    /// What the trigger of the harness popup announces.
    const TRIGGER: &str = "Add something";
    /// The choice that can be taken.
    const AVAILABLE: &str = "Available choice";
    /// The choice that states why it cannot.
    const BLOCKED: &str = "Blocked choice";

    /// One [`super::command_popup`] driven by keyboard and pointer.
    ///
    /// Rendered on its own rather than through a page, because what is under
    /// test is the popup's own interaction contract and a route around it
    /// would put a page's layout between the assertion and the row.
    ///
    /// Each pass keeps the accessibility tree it published, so a row is found
    /// by the string a screen reader is given and the focused widget is named
    /// by looking its id up in that same tree — an AccessKit node id is the
    /// egui id's value, which is what makes the two tables joinable.
    struct PopupHarness {
        ctx: egui::Context,
        choices: Vec<super::PopupChoice>,
        picked: Option<usize>,
        nodes: Vec<(u64, String, egui::Rect)>,
    }

    impl PopupHarness {
        /// A harness with one takeable choice and one refused one, settled.
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::ui::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let mut popup = Self {
                ctx,
                choices: vec![
                    super::PopupChoice {
                        label: AVAILABLE.to_owned(),
                        detail: None,
                        unavailable: None,
                    },
                    super::PopupChoice {
                        label: BLOCKED.to_owned(),
                        detail: None,
                        unavailable: Some("already declared"),
                    },
                ],
                picked: None,
                nodes: Vec::new(),
            };
            // Twice: the first pass builds the font set and the second lays
            // out against it, so a rectangle measured here is the one the
            // control ends up in.
            popup.pass(Vec::new());
            popup.pass(Vec::new());
            popup
        }

        fn pass(&mut self, events: Vec<egui::Event>) {
            let choices = &self.choices;
            let mut picked = None;
            let output = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(420.0, 320.0),
                    )),
                    events,
                    ..egui::RawInput::default()
                },
                |ui| {
                    picked = super::command_popup(
                        ui,
                        "page-kit.popup-keyboard",
                        crate::ui::widgets::Button::new(TRIGGER),
                        "nothing can be added",
                        choices,
                    );
                },
            );
            self.picked = picked;
            self.nodes = output
                .platform_output
                .accesskit_update
                .map(|update| {
                    update
                        .nodes
                        .iter()
                        .filter_map(|(id, node)| {
                            let label = node.label()?.to_owned();
                            let bounds = node.bounds()?;
                            Some((
                                id.0,
                                label,
                                egui::Rect::from_min_max(
                                    egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                                    egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                                ),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
        }

        /// Press and release the pointer over the control announcing `label`.
        fn click(&mut self, label: &str) {
            let at = self
                .nodes
                .iter()
                .find(|(_, announced, _)| announced.as_str() == label)
                .unwrap_or_else(|| panic!("no control announces {label:?}: {:?}", self.announced()))
                .2
                .center();
            self.pass(vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                },
            ]);
            self.pass(Vec::new());
        }

        fn key(&mut self, key: egui::Key) {
            self.pass(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }]);
        }

        /// What the widget holding keyboard focus announces, if anything.
        fn focused(&self) -> Option<String> {
            let id = self.ctx.memory(egui::Memory::focused)?;
            self.nodes
                .iter()
                .find(|(node, _, _)| *node == id.value())
                .map(|(_, label, _)| label.clone())
        }

        fn announced(&self) -> Vec<&str> {
            self.nodes
                .iter()
                .map(|(_, label, _)| label.as_str())
                .collect()
        }
    }

    /// A popup row is taken from the keyboard, and taking it dismisses the list.
    ///
    /// The rows were click-sensed and announced correctly from the start, so
    /// egui already turned Space and Enter on the focused row into a click.
    /// What it does not do is close the list: a `CloseOnClick` popup is
    /// dismissed by a *pointer* click and by nothing else, so the keyboard
    /// path added the dimension and left the choices standing over the page.
    #[test]
    fn a_command_popup_row_is_taken_from_the_keyboard() {
        let mut popup = PopupHarness::new();
        popup.click(TRIGGER);
        assert!(
            popup.announced().contains(&AVAILABLE),
            "the trigger opens the list; it announced {:?}",
            popup.announced()
        );

        // Whether the click left focus on the trigger is egui's business, so
        // the walk is bounded rather than counted.
        for _ in 0..4 {
            if popup.focused().as_deref() == Some(AVAILABLE) {
                break;
            }
            popup.key(egui::Key::Tab);
        }
        assert_eq!(
            popup.focused().as_deref(),
            Some(AVAILABLE),
            "tabbing reaches the takeable row; focus sat on {:?}",
            popup.focused()
        );

        popup.key(egui::Key::Enter);
        assert_eq!(
            popup.picked,
            Some(0),
            "Enter on the focused row takes that choice"
        );
        popup.pass(Vec::new());
        assert!(
            !popup.announced().contains(&AVAILABLE),
            "and the list closes behind it; it still announced {:?}",
            popup.announced()
        );
    }

    /// A refused row is listed, and keyboard focus never lands on it.
    ///
    /// The list keeps every choice the domain has, including the ones that
    /// cannot be taken — a list that silently shortens teaches nothing. But a
    /// refused row is not a control: it senses hover only, which is also what
    /// keeps it out of the tab order, so the keyboard walks exactly the rows
    /// that can be acted on.
    #[test]
    fn an_unavailable_command_popup_row_is_listed_but_never_focused() {
        let mut popup = PopupHarness::new();
        popup.click(TRIGGER);
        assert!(
            popup.announced().contains(&BLOCKED),
            "a refused choice stays listed; it announced {:?}",
            popup.announced()
        );

        let mut visited = Vec::new();
        for _ in 0..6 {
            popup.key(egui::Key::Tab);
            if let Some(label) = popup.focused() {
                visited.push(label);
            }
        }
        assert!(
            visited.iter().any(|label| label.as_str() == AVAILABLE),
            "the walk reached the takeable row; it visited {visited:?}"
        );
        assert!(
            !visited.iter().any(|label| label.as_str() == BLOCKED),
            "and never the refused one; it visited {visited:?}"
        );
    }
}
