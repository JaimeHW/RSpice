//! A dock's header: its pages as strip tabs standing on a rule, and the
//! dock's own actions at the right end.
//!
//! The strip is the one place an underline marks a choice: the open page's
//! tab is underlined edge to edge, down on the strip's rule, which joins the
//! tab to the page under it. A collapsed dock underlines none, and a press on
//! any tab asks to open it on that page. A tab's count is a number, not a
//! verdict, so its pill is neutral. The strip holds only the pages and what
//! acts on the dock itself, the same on every page; a page's own controls go
//! on a band under it. The tabs are one keyboard stop, the current one, and
//! the arrows, Home and End move between them.

use std::hash::Hash;

use egui::{Id, Key, Modifiers, Rect, Sense, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2};

use crate::panels::WorkbenchIcon;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};
use crate::widgets::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, Problem};

/// Every strip of page tabs stands this tall under a fine pointer: a dock's
/// pages, a side panel's, a result's views. One height, so the strips beside
/// and below one another read as one kind of row and their rules meet. On a
/// [`row_grid`](crate::panels::row_grid) it is one row of the grid.
pub const TAB_STRIP_H: f32 = 31.0;
/// The open tab's underline.
const UNDERLINE: f32 = 2.0;
/// From a tab's edge to its words, and from its words or pill to its other
/// edge.
const TAB_PAD: f32 = 10.0;
/// A count's pill: its height, the least width, each digit's advance, and
/// the gap before it.
const PILL_H: f32 = 15.0;
const PILL_MIN_W: f32 = 15.0;
const PILL_DIGIT_W: f32 = 6.5;
const PILL_GAP: f32 = 4.0;
/// The unsaved mark after a tab's words, a document tab's dot, its gap from
/// the words, and the room the two take: a table cell's dot.
pub(super) const UNSAVED_DOT: f32 = 6.0;
pub(super) const UNSAVED_GAP: f32 = 5.0;
pub(super) const UNSAVED_ROOM: f32 = UNSAVED_GAP + UNSAVED_DOT;
/// A dock action's side, under a pointer or a finger, its icon's, and the
/// gap after each action.
const ACTION_SIDE: f32 = 27.0;
const ACTION_ICON: f32 = 16.0;
const ACTION_GAP: f32 = 3.0;

/// One page's tab.
#[derive(Debug, Clone, Copy)]
pub struct StripTab<'a> {
    label: &'a str,
    count: usize,
    detail: Option<&'a str>,
    unsaved: bool,
    problem: Option<Problem>,
    hint: Option<&'a str>,
}

impl<'a> StripTab<'a> {
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            count: 0,
            detail: None,
            unsaved: false,
            problem: None,
            hint: None,
        }
    }

    /// The page holds edits not applied yet: the tab carries a document
    /// tab's unsaved mark after its words, and says so.
    #[must_use]
    pub const fn unsaved(mut self, unsaved: bool) -> Self {
        self.unsaved = unsaved;
        self
    }

    /// The page holds a problem: the tab carries its mark after its words,
    /// so it shows while another page is open, and says so.
    #[must_use]
    pub const fn problem(mut self, problem: Option<Problem>) -> Self {
        self.problem = problem;
        self
    }

    /// The count in the tab's pill; none shows no pill.
    #[must_use]
    pub const fn count(mut self, count: usize) -> Self {
        self.count = count;
        self
    }

    /// What the count is made of, under the pointer and read with the tab:
    /// "2 errors, 1 warning".
    #[must_use]
    pub const fn detail(mut self, detail: &'a str) -> Self {
        self.detail = Some(detail);
        self
    }

    /// Words under the pointer only, such as what pressing the tab does. A
    /// tab with a [`Self::detail`] shows that instead.
    #[must_use]
    pub const fn hint(mut self, hint: &'a str) -> Self {
        self.hint = Some(hint);
        self
    }
}

/// One action on the dock itself, such as Maximize or Collapse.
#[derive(Debug, Clone, Copy)]
pub struct DockAction<'a> {
    icon: WorkbenchIcon,
    label: &'a str,
    on: bool,
}

impl<'a> DockAction<'a> {
    /// An action showing `icon`, named `label` under the pointer and to
    /// assistive technology.
    #[must_use]
    pub const fn new(icon: WorkbenchIcon, label: &'a str) -> Self {
        Self {
            icon,
            label,
            on: false,
        }
    }

    /// The action is a state that is on, such as a maximized dock.
    #[must_use]
    pub const fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
}

/// What a [`DockStrip`] reported this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DockStripResponse {
    /// The tab the reader asked for, by a press or a key.
    pub tab: Option<usize>,
    /// The action the reader pressed.
    pub action: Option<usize>,
}

/// A dock's header strip.
#[derive(Debug, Clone, Copy)]
pub struct DockStrip<'a> {
    id: Id,
    name: &'a str,
    tabs: &'a [StripTab<'a>],
    current: usize,
    open: bool,
    actions: &'a [DockAction<'a>],
    height: Option<f32>,
    reveal: bool,
    fill: bool,
}

impl<'a> DockStrip<'a> {
    /// A strip of `tabs` that assistive technology calls `name`, the first
    /// tab current and its page open.
    #[must_use]
    pub fn new(
        id_salt: impl Hash + std::fmt::Debug,
        name: &'a str,
        tabs: &'a [StripTab<'a>],
    ) -> Self {
        Self {
            id: Id::new(("dock-strip", id_salt)),
            name,
            tabs,
            current: 0,
            open: true,
            actions: &[],
            height: None,
            reveal: false,
            fill: false,
        }
    }

    /// The tabs share the strip's width equally, edge to edge, each with its
    /// words centred: a panel's pages, so the open page's underline meets the
    /// panel's edge on its side.
    #[must_use]
    pub const fn fill(mut self, fill: bool) -> Self {
        self.fill = fill;
        self
    }

    /// Bring the current tab into view this frame, in a strip that scrolls
    /// sideways because it is wider than its window.
    #[must_use]
    pub const fn reveal_current(mut self, reveal: bool) -> Self {
        self.reveal = reveal;
        self
    }

    /// How wide the tabs stand, before the dock's actions: a strip given
    /// less is cut at its right end, so a page that may be that narrow lets
    /// it scroll sideways.
    #[must_use]
    pub fn tabs_width(&self, ui: &Ui) -> f32 {
        self.tabs
            .iter()
            .map(|tab| self.tab_width(ui, tab))
            .sum::<f32>()
            + self.actions.len() as f32 * (ACTION_SIDE + ACTION_GAP)
    }

    /// One tab's width: its words between its pads, then its unsaved mark,
    /// its problem's mark and its pill.
    fn tab_width(&self, ui: &Ui, tab: &StripTab<'_>) -> f32 {
        let t = Tokens::get(ui.ctx());
        let words = ui
            .painter()
            .layout_no_wrap(tab.label.to_owned(), tab_font(), t.color.text_dim)
            .size()
            .x;
        2.0 * TAB_PAD
            + words
            + pill_room(tab.count)
            + if tab.unsaved { UNSAVED_ROOM } else { 0.0 }
            + if tab.problem.is_some() {
                PROBLEM_MARK_ADVANCE
            } else {
                0.0
            }
    }

    /// The strip spans `height` instead of a dock strip's own: a strip that
    /// stands beside a bar and shares its rule spans the bar's rows, so the
    /// tabs of both run from the same top to the same rule.
    #[must_use]
    pub const fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    /// The dock's current page, and whether the dock shows it: a collapsed
    /// dock underlines no tab, and its current tab stays the keyboard stop.
    #[must_use]
    pub const fn current(mut self, index: usize, open: bool) -> Self {
        self.current = index;
        self.open = open;
        self
    }

    /// The dock's own actions, in reading order, at the strip's right end.
    #[must_use]
    pub const fn actions(mut self, actions: &'a [DockAction<'a>]) -> Self {
        self.actions = actions;
        self
    }

    /// Lay the strip across the available width.
    pub fn show(self, ui: &mut Ui) -> DockStripResponse {
        let t = Tokens::get(ui.ctx());
        let height = self
            .height
            .or_else(|| crate::panels::grid_row(ui))
            .unwrap_or(TAB_STRIP_H);
        let (strip, strip_response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(1.0), height), Sense::hover());
        let name = self.name;
        // The strip's name and bounds first, then its role, which the
        // widget's own role would otherwise overwrite.
        strip_response
            .widget_info(|| WidgetInfo::labeled(WidgetType::Other, ui.is_enabled(), name));
        ui.ctx().accesskit_node_builder(strip_response.id, |node| {
            node.set_role(egui::accesskit::Role::TabList);
            node.set_label(name);
        });
        // Painted before the tabs, so the open tab's underline lies over it.
        if self.open {
            ui.painter().hline(
                strip.x_range(),
                strip.bottom() - 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
        }
        let mut response = DockStripResponse::default();
        let side = ACTION_SIDE;
        let actions_width = self.actions.len() as f32 * (side + ACTION_GAP);
        let mut left = strip.right() - actions_width;
        for (index, action) in self.actions.iter().enumerate() {
            let rect =
                Rect::from_min_size(pos2(left, strip.center().y - side * 0.5), Vec2::splat(side));
            if self.action(ui, index, action, rect) {
                response.action = Some(index);
            }
            left += side + ACTION_GAP;
        }
        let room = Rect::from_x_y_ranges(
            strip.left()..=(strip.right() - actions_width).max(strip.left()),
            strip.y_range(),
        );
        response.tab = self.tabs(ui, room);
        response
    }

    /// The tabs from `room`'s left edge, cut at its right one. Returns the
    /// tab the reader asked for.
    fn tabs(&self, ui: &Ui, room: Rect) -> Option<usize> {
        let t = Tokens::get(ui.ctx());
        let font = tab_font();
        let painter = ui.painter().with_clip_rect(room.intersect(ui.clip_rect()));
        let mut asked = None;
        let mut moved = None;
        let mut left = room.left();
        for (index, tab) in self.tabs.iter().enumerate() {
            let galley =
                ui.painter()
                    .layout_no_wrap(tab.label.to_owned(), font.clone(), t.color.text_dim);
            let digits = tab.count.to_string();
            let pill_w = pill_width(tab.count);
            let natural = self.tab_width(ui, tab);
            let width = if self.fill {
                room.width() / self.tabs.len() as f32
            } else {
                natural
            };
            let words_width = galley.size().x;
            let rect = Rect::from_min_size(pos2(left, room.top()), vec2(width, room.height()));
            left += width;
            // Where the words start: after the tab's pad, or centred with
            // their pill or mark in a tab wider than they need.
            let words_left = rect.center().x - (natural - 2.0 * TAB_PAD) * 0.5;
            let current = index == self.current;
            let selected = current && self.open;
            // One keyboard stop for the strip: the current tab.
            let mut sense = Sense::click();
            if !current {
                sense = sense.difference(Sense::focusable_noninteractive());
            }
            let id = self.tab_id(index);
            let tab_response = ui.interact(rect.intersect(room), id, sense);
            let spoken = match (tab.detail, tab.count) {
                (Some(detail), _) => format!("{}, {detail}", tab.label),
                (None, 0) => tab.label.to_owned(),
                (None, count) => format!("{}, {count}", tab.label),
            };
            tab_response.widget_info(|| {
                WidgetInfo::selected(
                    WidgetType::SelectableLabel,
                    ui.is_enabled(),
                    selected,
                    &spoken,
                )
            });
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::accesskit::Role::Tab);
                node.set_selected(selected);
                let said = [
                    tab.unsaved.then_some("Unsaved changes."),
                    tab.problem.map(|problem| match problem {
                        Problem::Warning => "Has a warning.",
                        Problem::Failure => "Has an error.",
                    }),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
                if !said.is_empty() {
                    node.set_description(said.join(" "));
                }
            });
            if current && self.reveal {
                tab_response.scroll_to_me(None);
            }
            if tab_response.hovered() {
                // The hover runs the strip's height and stops short of its
                // rule.
                let fill = if self.open {
                    rect.with_max_y(rect.bottom() - 1.0)
                } else {
                    rect
                };
                painter.rect_filled(fill, 0.0, t.color.bg_hover);
            }
            let ink = if selected {
                t.color.text
            } else {
                t.color.text_dim
            };
            painter.galley(
                pos2(words_left, rect.center().y - galley.size().y * 0.5),
                galley,
                ink,
            );
            if tab.count > 0 {
                let pill = Rect::from_center_size(
                    pos2(
                        words_left + natural - 2.0 * TAB_PAD - pill_w * 0.5,
                        rect.center().y,
                    ),
                    vec2(pill_w, PILL_H),
                );
                painter.rect_filled(pill, PILL_H * 0.5, t.color.bg_active);
                painter.text(
                    pill.center(),
                    egui::Align2::CENTER_CENTER,
                    digits,
                    theme::mono(tokens::FS_1, FontWeight::Medium),
                    t.color.text_dim,
                );
            }
            if tab.unsaved {
                // A live state, not a warning: the secondary text tone.
                painter.circle_filled(
                    pos2(
                        words_left + words_width + UNSAVED_GAP + UNSAVED_DOT * 0.5,
                        rect.center().y,
                    ),
                    UNSAVED_DOT * 0.5,
                    t.color.text_dim,
                );
            }
            if let Some(problem) = tab.problem {
                let unsaved = if tab.unsaved { UNSAVED_ROOM } else { 0.0 };
                let left = words_left + words_width + unsaved + PROBLEM_MARK_GAP;
                crate::widgets::paint_problem_mark(
                    &painter,
                    Rect::from_min_size(
                        pos2(left, rect.center().y - PROBLEM_MARK_SIDE * 0.5),
                        Vec2::splat(PROBLEM_MARK_SIDE),
                    ),
                    problem,
                );
            }
            if selected {
                painter.rect_filled(
                    rect.with_min_y(rect.bottom() - UNDERLINE),
                    0.0,
                    t.color.accent,
                );
            }
            theme::paint_focus_ring(ui, &tab_response, rect.intersect(room));
            if tab_response.clicked() {
                asked = Some(index);
            }
            if tab_response.has_focus() {
                moved = self.step(ui, index).or(moved);
            }
            if let Some(words) = tab.detail.or(tab.hint) {
                let _ = tab_response.on_hover_text(words);
            }
        }
        if let Some(index) = moved {
            ui.memory_mut(|memory| memory.request_focus(self.tab_id(index)));
        }
        moved.or(asked)
    }

    /// The tab the arrows, Home or End move to from the focused tab at
    /// `index`, wrapping at the ends.
    fn step(&self, ui: &Ui, index: usize) -> Option<usize> {
        let last = self.tabs.len().checked_sub(1)?;
        ui.input_mut(|input| {
            if input.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                Some(if index == 0 { last } else { index - 1 })
            } else if input.consume_key(Modifiers::NONE, Key::ArrowRight) {
                Some(if index >= last { 0 } else { index + 1 })
            } else if input.consume_key(Modifiers::NONE, Key::Home) {
                Some(0)
            } else if input.consume_key(Modifiers::NONE, Key::End) {
                Some(last)
            } else {
                None
            }
        })
    }

    fn tab_id(&self, index: usize) -> Id {
        self.id.with(("tab", index))
    }

    /// One dock action at `rect`. Returns whether the reader pressed it.
    fn action(&self, ui: &Ui, index: usize, action: &DockAction<'_>, rect: Rect) -> bool {
        let t = Tokens::get(ui.ctx());
        let response = ui.interact(rect, self.id.with(("action", index)), Sense::click());
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), action.on, action.label)
        });
        // A state that is on is a neutral fill, never the accent.
        if action.on {
            ui.painter().rect_filled(rect, t.radius, t.color.bg_active);
        } else if response.hovered() {
            ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
        }
        let ink = if ui.is_enabled() {
            t.color.text_dim
        } else {
            t.color.text_faint
        };
        action.icon.paint(
            ui.painter(),
            Rect::from_center_size(rect.center(), Vec2::splat(ACTION_ICON)),
            ink,
        );
        theme::paint_focus_ring(ui, &response, rect);
        response.on_hover_text(action.label).clicked()
    }
}

/// The font a tab's words are set in.
fn tab_font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

/// A count's pill width.
fn pill_width(count: usize) -> f32 {
    (count.to_string().len() as f32 * PILL_DIGIT_W + 2.0 * PILL_GAP).max(PILL_MIN_W)
}

/// The room a count's pill takes after a tab's words; none without a count.
fn pill_room(count: usize) -> f32 {
    if count > 0 {
        pill_width(count) + PILL_GAP
    } else {
        0.0
    }
}
