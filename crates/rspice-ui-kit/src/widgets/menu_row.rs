//! A popup menu's row that shows a mark: a check box that turns one thing on
//! or off, or a radio mark that picks one of a group; or a command among
//! such rows, which shows none.
//!
//! The row is laid out on the title bar menus' columns, the mark where their
//! check stands and the words where theirs start, so a context menu that
//! mixes these rows with its commands keeps one column of words. The marks
//! are the kit's own box and ring, the ones a form and a table draw.
//!
//! A row closes its menu when pressed unless it stays open: a menu of
//! settings the reader may change several of in one visit keeps its rows
//! open. Such a menu's popup closes on a click outside only
//! ([`egui::PopupCloseBehavior::CloseOnClickOutside`]); the rows that do not
//! stay open close it themselves. Every row takes the keyboard's focus, so
//! the arrows walk the menu and Space or Enter presses the row they reach.

use egui::{Rect, Response, Sense, Ui, Vec2, pos2};

use super::{CHECK_BOX_SIDE, CheckState, paint_check_box, paint_radio_mark};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// From the row's left edge to its mark's slot, and the slot's side.
const MARK_LEFT: f32 = 7.0;
const MARK_SLOT: f32 = 17.0;
/// From the row's left edge to its words.
const WORDS_LEFT: f32 = 31.0;
/// From the row's right edge to its shortcut.
const TRAILING_INSET: f32 = 7.0;
/// From a row's name to its figure, and from the figure to its note.
const FIGURE_GAP: f32 = 12.0;

/// What a row's mark is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuMark {
    /// A check box, ticked while true: one thing on or off.
    Check(bool),
    /// A radio mark, filled while true: the chosen one of a group.
    Radio(bool),
    /// No mark: a command among marked rows, its words in their column.
    Blank,
}

/// One row of a popup menu: marked, or a command among marked rows.
#[derive(Debug, Clone, Copy)]
pub struct MenuRow<'a> {
    label: &'a str,
    mark: MenuMark,
    shortcut: &'a str,
    enabled: bool,
    stays_open: bool,
    /// A figure whose right edge stands this far past where the words
    /// start, and the note after it.
    figure: Option<(&'a str, f32)>,
    note: &'a str,
}

impl<'a> MenuRow<'a> {
    /// A row with a check box, ticked while `on`.
    #[must_use]
    pub const fn check(label: &'a str, on: bool) -> Self {
        Self::with(label, MenuMark::Check(on))
    }

    /// A row with a radio mark, filled while it is the group's `chosen` one.
    #[must_use]
    pub const fn radio(label: &'a str, chosen: bool) -> Self {
        Self::with(label, MenuMark::Radio(chosen))
    }

    /// A row with no mark: a command in a menu of marked rows, its words
    /// where theirs start.
    #[must_use]
    pub const fn command(label: &'a str) -> Self {
        Self::with(label, MenuMark::Blank)
    }

    const fn with(label: &'a str, mark: MenuMark) -> Self {
        Self {
            label,
            mark,
            shortcut: "",
            enabled: true,
            stays_open: false,
            figure: None,
            note: "",
        }
    }

    /// A row that names a quantity: its name and `figure` in the code face,
    /// the figure's right edge `figure_end` past where the words start so
    /// the figures of a menu's rows end on one line, and `note`, what it
    /// is, dim after them. [`figure_end`] finds that line for the rows.
    #[must_use]
    pub const fn figure(mut self, figure: &'a str, figure_end: f32, note: &'a str) -> Self {
        self.figure = Some((figure, figure_end));
        self.note = note;
        self
    }

    /// The keys that do the same, faint at the row's right end.
    #[must_use]
    pub const fn shortcut(mut self, keys: &'a str) -> Self {
        self.shortcut = keys;
        self
    }

    /// Whether the row can be pressed; a disabled row still takes the
    /// focus, so the keys walk every row the reader sees.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// The menu stays open when this row is pressed.
    #[must_use]
    pub const fn stays_open(mut self) -> Self {
        self.stays_open = true;
        self
    }

    /// The width of a popup menu that shows the row's words and shortcut
    /// whole, its frame's margins and edges included: what a menu of such
    /// rows is sized to, since a row takes whatever width the menu gives it.
    pub fn width(&self, ui: &Ui) -> f32 {
        let measure = |text: &str, font| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
                .size()
                .x
        };
        let words = match self.figure {
            Some((_, end)) => {
                end + FIGURE_GAP
                    + measure(self.note, theme::sans(tokens::FS_0, FontWeight::Regular))
            }
            None => measure(self.label, theme::sans(tokens::FS_0, FontWeight::Regular)),
        };
        let shortcut = if self.shortcut.is_empty() {
            0.0
        } else {
            measure(
                self.shortcut,
                theme::mono(tokens::FS_0, FontWeight::Regular),
            ) + TRAILING_INSET
        };
        let frame = ui.spacing().menu_margin.sum().x + 2.0 * ui.visuals().window_stroke.width;
        WORDS_LEFT + words + shortcut + TRAILING_INSET + frame
    }

    /// Lay the row across the menu. Its response is clicked when the reader
    /// pressed it; a check row's new state is the opposite of the one it
    /// was given.
    pub fn show(self, ui: &mut Ui) -> Response {
        let t = Tokens::get(ui.ctx());
        let height = tokens::MENU_ROW_HEIGHT;
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
        let (kind, role, on) = match self.mark {
            MenuMark::Check(on) => (
                egui::WidgetType::Checkbox,
                egui::accesskit::Role::MenuItemCheckBox,
                Some(on),
            ),
            MenuMark::Radio(on) => (
                egui::WidgetType::RadioButton,
                egui::accesskit::Role::MenuItemRadio,
                Some(on),
            ),
            MenuMark::Blank => (
                egui::WidgetType::Button,
                egui::accesskit::Role::MenuItem,
                None,
            ),
        };
        response.widget_info(|| match on {
            Some(on) => egui::WidgetInfo::selected(kind, self.enabled, on, self.label),
            None => egui::WidgetInfo::labeled(kind, self.enabled, self.label),
        });
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(role);
            if let Some(on) = on {
                node.set_toggled(on.into());
            }
            if self.enabled && !self.shortcut.is_empty() {
                node.set_keyboard_shortcut(self.shortcut);
            }
        });
        if ui.is_rect_visible(rect) {
            // The pointer lights only a row it can press; the keyboard's
            // focus lights any row, so the reader sees where it is.
            let highlighted = response.has_focus() || (self.enabled && response.hovered());
            if highlighted {
                ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
            }
            let slot = Rect::from_min_size(
                pos2(rect.left() + MARK_LEFT, rect.center().y - MARK_SLOT * 0.5),
                Vec2::splat(MARK_SLOT),
            );
            let mark = Rect::from_center_size(slot.center(), Vec2::splat(CHECK_BOX_SIDE));
            match self.mark {
                MenuMark::Check(on) => paint_check_box(
                    ui.painter(),
                    mark,
                    CheckState::from(on),
                    self.enabled,
                    highlighted,
                ),
                MenuMark::Radio(on) => {
                    paint_radio_mark(ui.painter(), mark, on, self.enabled, highlighted);
                }
                MenuMark::Blank => {}
            }
            let ink = if !self.enabled {
                t.color.text_dim.gamma_multiply(0.4)
            } else if highlighted {
                t.color.text
            } else {
                t.color.text_dim
            };
            let shortcut_font = theme::mono(tokens::FS_0, FontWeight::Regular);
            let shortcut_width = if self.shortcut.is_empty() {
                0.0
            } else {
                let galley = ui.painter().layout_no_wrap(
                    self.shortcut.to_owned(),
                    shortcut_font.clone(),
                    t.color.text_faint,
                );
                let width = galley.size().x;
                ui.painter().galley(
                    pos2(
                        rect.right() - TRAILING_INSET - width,
                        rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    t.color.text_faint,
                );
                width + TRAILING_INSET
            };
            let words_left = rect.left() + WORDS_LEFT;
            let words_right = (rect.right() - TRAILING_INSET - shortcut_width).max(words_left);
            let font = theme::sans(tokens::FS_0, FontWeight::Regular);
            if let Some((figure, end)) = self.figure {
                let code = theme::mono(tokens::FS_0, FontWeight::Regular);
                let painter = ui.painter();
                painter.text(
                    pos2(words_left, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    self.label,
                    code.clone(),
                    ink,
                );
                painter.text(
                    pos2(words_left + end, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    figure,
                    code,
                    ink,
                );
                let note_left = words_left + end + FIGURE_GAP;
                let note = crate::panels::elide_text(ui, self.note, &font, words_right - note_left);
                ui.painter().text(
                    pos2(note_left, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    note,
                    font,
                    if self.enabled {
                        t.color.text_faint
                    } else {
                        t.color.text_faint.gamma_multiply(0.4)
                    },
                );
            } else {
                let shown =
                    crate::panels::elide_text(ui, self.label, &font, words_right - words_left);
                ui.painter().text(
                    pos2(words_left, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    font,
                    ink,
                );
            }
        }
        theme::paint_focus_ring_outset(ui, &response, rect);
        if self.enabled && response.clicked() && !self.stays_open {
            ui.close();
        }
        if self.enabled {
            response
        } else {
            // It keeps the focus and the hover, and reports no press: the
            // row is allocated to take a press, so a disabled one drops it.
            let mut response = response;
            super::mark_response_disabled(&mut response);
            response.flags.remove(
                egui::response::Flags::CLICKED
                    | egui::response::Flags::FAKE_PRIMARY_CLICKED
                    | egui::response::Flags::LONG_TOUCHED,
            );
            response
        }
    }
}

/// How far past where a menu's words start the figures of rows given as
/// `(name, figure)` end: past the widest name, a gap, and the widest
/// figure, so each row's figure ends on one line.
pub fn figure_end<'a>(ui: &Ui, rows: impl IntoIterator<Item = (&'a str, &'a str)>) -> f32 {
    let code = theme::mono(tokens::FS_0, FontWeight::Regular);
    let measure = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), code.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let (names, figures) = rows
        .into_iter()
        .fold((0.0_f32, 0.0_f32), |(names, figures), (name, figure)| {
            (names.max(measure(name)), figures.max(measure(figure)))
        });
    names + FIGURE_GAP + figures
}

/// A group of radio rows, `options` in order with `chosen` filled. Returns
/// the option the reader pressed.
pub fn menu_radio_rows(
    ui: &mut Ui,
    options: &[&str],
    chosen: usize,
    stays_open: bool,
) -> Option<usize> {
    let mut pressed = None;
    for (index, option) in options.iter().enumerate() {
        let mut row = MenuRow::radio(option, index == chosen);
        if stays_open {
            row = row.stays_open();
        }
        if row.show(ui).clicked() {
            pressed = Some(index);
        }
    }
    pressed
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use crate::raster::HeadlessContext as _;
    use egui::{
        CentralPanel, Context, Event, Id, Modifiers, PointerButton, Popup, PopupCloseBehavior,
        Pos2, RawInput,
    };

    use super::*;

    const POPUP: &str = "menu-row-test";

    /// A frame of a menu, open on its first frame and kept by egui after
    /// that, laid out by `rows`; returns what `rows` returned while the menu
    /// showed.
    fn frame<R>(
        ctx: &Context,
        events: Vec<Event>,
        behavior: PopupCloseBehavior,
        mut rows: impl FnMut(&mut Ui) -> R,
    ) -> Option<R> {
        let mut out = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_headless(input, |ui| {
            CentralPanel::default().show(ui, |ui| {
                let anchor = ui.button("Menu");
                out = crate::widgets::menu_popup(&anchor)
                    .id(Id::new(POPUP))
                    .close_behavior(behavior)
                    .show(|ui| rows(ui))
                    .map(|shown| shown.inner);
            });
        });
        out
    }

    fn click(at: Pos2) -> Vec<Event> {
        let edge = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        vec![Event::PointerMoved(at), edge(true), edge(false)]
    }

    fn context() -> Context {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        Popup::open_id(&ctx, Id::new(POPUP));
        ctx
    }

    #[test]
    fn a_radio_row_reports_its_choice_in_the_group() {
        let ctx = context();
        let options = ["All node voltages", "Selected only"];
        // The same rows the group lays out, one by one, to find the second
        // once the menu has settled where it opens.
        let mut second = None;
        for _ in 0..3 {
            second = frame(&ctx, Vec::new(), PopupCloseBehavior::CloseOnClick, |ui| {
                let _ = MenuRow::radio(options[0], true).show(ui);
                MenuRow::radio(options[1], false).show(ui).rect
            });
        }
        let second = second.expect("the menu is open");
        let pressed = frame(
            &ctx,
            click(second.center()),
            PopupCloseBehavior::CloseOnClick,
            |ui| menu_radio_rows(ui, &options, 0, false),
        );
        assert_eq!(pressed.flatten(), Some(1), "the second option was chosen");
        let _ = frame(&ctx, Vec::new(), PopupCloseBehavior::CloseOnClick, |ui| {
            menu_radio_rows(ui, &options, 1, false)
        });
        assert!(
            !Popup::is_id_open(&ctx, Id::new(POPUP)),
            "a row that does not stay open closes its menu"
        );
    }

    #[test]
    fn a_check_row_that_stays_open_keeps_its_menu_open() {
        let ctx = context();
        let mut plot = true;
        let behavior = PopupCloseBehavior::CloseOnClickOutside;
        let row = |ui: &mut Ui, plot: bool| {
            MenuRow::check("Plot while running", plot)
                .stays_open()
                .show(ui)
        };
        let mut at = None;
        for _ in 0..3 {
            at = frame(&ctx, Vec::new(), behavior, |ui| row(ui, plot).rect);
        }
        let at = at.expect("the menu is open").center();
        let pressed = frame(&ctx, click(at), behavior, |ui| row(ui, plot).clicked());
        if pressed == Some(true) {
            plot = !plot;
        }
        assert!(!plot, "the press clears the tick");
        let shown = frame(&ctx, Vec::new(), behavior, |ui| row(ui, plot).clicked());
        assert!(shown.is_some(), "the menu is still open");
        assert!(Popup::is_id_open(&ctx, Id::new(POPUP)));
    }
}
