//! The one toolbar row every Verify page opens with, and its empty state.
//!
//! The row holds five things and no others: the page's title; the test it
//! states, as a selector, only in a project of several; which run the page
//! reads, as a selector, only when there is more than one run it could
//! read; one plain summary line in neutral text, with a problem's mark in front
//! only when something fails; and on the right, the page's views as one
//! segmented group, then its actions. There is no
//! subtitle explaining the page and no tile of big numbers: a page that has
//! nothing to show says what produces data, on one line, with the action that
//! produces it.
//!
//! Nothing on the row overlaps. The summary takes the room between the title
//! and the actions and elides there, its whole text on hover. Actions that
//! do not fit beside it fold, from the last, behind one More button that
//! lists them in order; only when not even that fits does the summary drop
//! to a line of its own, and the title elides last of all.

use egui::{Rect, Sense, Ui, pos2, vec2};

use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Button, MenuRow, Problem, SegmentedWidth, menu_button, paint_problem_mark, segmented,
    segmented_natural_width, select, select_named_with_details, select_value_width, select_width,
};
use crate::workbench::design_system::elide_text;

use crate::ui::widgets::table::TABLE_EDGE_INSET;

#[cfg(test)]
mod tests;

/// Height of the toolbar row: a control and its padding above and below.
pub const TOOLBAR_H: f32 = 36.0;
/// Height of the line a summary drops to when the row cannot hold it.
const SUMMARY_LINE_H: f32 = 22.0;
/// Space between the title, the run selector, the summary and the actions.
const GROUP_GAP: f32 = 16.0;
/// Space between two actions.
const ACTION_GAP: f32 = 6.0;
/// The least the run selector takes, and the most it grows to where the row
/// has room to say each of its choices whole.
const RUN_SELECT_W: f32 = 190.0;
const RUN_SELECT_MAX_W: f32 = 280.0;
/// The most the test's name takes after the title, and the space before it.
const TEST_SELECT_MAX_W: f32 = 220.0;
const TITLE_TEST_GAP: f32 = 10.0;
/// Least width a summary keeps on the toolbar's own line.
const SUMMARY_MIN_W: f32 = 140.0;
/// Space between a summary's words and the button after them.
const SUMMARY_ACTION_GAP: f32 = 10.0;
/// The button the actions that do not fit fold behind.
const MORE_LABEL: &str = "More";
const MORE_ACCESSIBLE_LABEL: &str = "More actions";
/// Width of the folded actions' menu, and one row's height with a fine
/// pointer.
const OVERFLOW_MENU_W: f32 = 220.0;
const OVERFLOW_ROW_H: f32 = 28.0;
/// A folded action's check mark, and the room it keeps before the words.
const CHECK_SIDE: f32 = 14.0;
const CHECK_ROOM: f32 = 28.0;
/// A problem mark before the summary, and the advance from it to the words:
/// the kit's own, so the summary matches every other marked line.
use crate::ui::widgets::{PROBLEM_MARK_ADVANCE as MARK_ADVANCE, PROBLEM_MARK_SIDE as MARK_SIDE};
/// Height of a page's empty-state line.
pub(super) const EMPTY_LINE_H: f32 = 40.0;

/// How a run of the summary's words is inked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SummaryInk {
    /// The words around the figures, in the summary's own dim text.
    Words,
    /// A figure the reader reads, in the primary text.
    Figure,
    /// What fails, in the failing tone.
    Failing,
}

/// The toolbar's one summary line.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub(super) text: String,
    pub(super) problem: Option<Problem>,
    /// The words in runs, each in its ink; empty for words all in one.
    pub(super) runs: Vec<(String, SummaryInk)>,
    /// Shorter forms of the same line, from the longest, for a row too
    /// narrow to hold it whole: the first that fits stands in its place.
    pub(super) shorter: Vec<Summary>,
    /// A bordered button standing right after the words, for what the line
    /// states the page is showing: the button undoes it.
    pub(super) action: Option<&'static str>,
}

impl Summary {
    pub(super) fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            problem: None,
            runs: Vec::new(),
            shorter: Vec::new(),
            action: None,
        }
    }

    /// A summary that reports something failing, behind the failure mark.
    pub fn failing(text: impl Into<String>) -> Self {
        Self {
            problem: Some(Problem::Failure),
            ..Self::plain(text)
        }
    }

    /// A summary the reader must look at before relying on the page.
    pub(super) fn warning(text: impl Into<String>) -> Self {
        Self {
            problem: Some(Problem::Warning),
            ..Self::plain(text)
        }
    }

    /// A summary set in runs, each in its own ink, behind `problem`'s mark.
    pub(super) fn in_runs(runs: Vec<(String, SummaryInk)>, problem: Option<Problem>) -> Self {
        Self {
            text: runs.iter().map(|(words, _)| words.as_str()).collect(),
            problem,
            runs,
            shorter: Vec::new(),
            action: None,
        }
    }

    /// The same summary with `shorter` forms to stand in for it where the
    /// row is too narrow, from the longest.
    #[must_use]
    pub(super) fn or_shorter(mut self, shorter: Vec<Self>) -> Self {
        self.shorter = shorter;
        self
    }

    /// The same summary, of a run something has changed since: `changed`
    /// says what and leads the line, behind a warning's mark where nothing
    /// fails. A row too narrow for the sentence says that the run is out of
    /// date.
    #[must_use]
    pub(super) fn of_run(self, changed: Option<String>) -> Self {
        let Some(changed) = changed else {
            return self;
        };
        let led_by = |words: &str, summary: &Self| {
            let lead = format!("{words} \u{b7} ");
            Self {
                text: format!("{lead}{}", summary.text),
                problem: Some(summary.problem.unwrap_or(Problem::Warning)),
                runs: if summary.runs.is_empty() {
                    Vec::new()
                } else {
                    std::iter::once((lead, SummaryInk::Words))
                        .chain(summary.runs.iter().cloned())
                        .collect()
                },
                shorter: Vec::new(),
                action: summary.action,
            }
        };
        let shorter = std::iter::once(&self)
            .chain(&self.shorter)
            .map(|form| led_by("Out of date", form))
            .collect();
        led_by(changed.trim_end_matches('.'), &self).or_shorter(shorter)
    }

    /// The same summary with the bordered button `label` after its words.
    #[must_use]
    pub(super) fn with_action(mut self, label: &'static str) -> Self {
        self.action = Some(label);
        self
    }

    /// Room the summary takes in `font`: its mark, its words and its button.
    fn width(&self, ui: &Ui, font: &egui::FontId) -> f32 {
        self.mark_room()
            + text_width(ui, &self.text, font)
            + self.action.map_or(0.0, |label| {
                SUMMARY_ACTION_GAP + Button::new(label).measured_width(ui)
            })
    }

    /// Room the problem's mark takes before the words.
    fn mark_room(&self) -> f32 {
        if self.problem.is_some() {
            MARK_ADVANCE
        } else {
            0.0
        }
    }
}

/// One action on the toolbar's right.
#[derive(Debug, Clone, Copy)]
pub(super) struct ToolbarAction<'a> {
    label: &'a str,
    enabled: bool,
    /// A latched control, and whether it is on.
    toggle: bool,
    toggled: bool,
    disabled_reason: Option<&'a str>,
    problem: Option<Problem>,
    /// The rows of the menu the action opens, when it opens one.
    checks: Option<&'a [MenuRow<'a>]>,
}

impl<'a> ToolbarAction<'a> {
    pub(super) fn new(label: &'a str) -> Self {
        Self {
            label,
            enabled: true,
            toggle: false,
            toggled: false,
            disabled_reason: None,
            problem: None,
            checks: None,
        }
    }

    /// An action that opens a menu of `rows` rather than acting: on the
    /// row, a menu button whose menu drops below it; folded behind More, a
    /// submenu of that menu.
    pub(super) fn menu(mut self, rows: &'a [MenuRow<'a>]) -> Self {
        self.checks = Some(rows);
        self
    }

    pub(super) fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// A latched control: lit while on, never in the accent, which is the
    /// Run control's alone, and checked in the More menu.
    pub(super) fn toggled(mut self, toggled: bool) -> Self {
        self.toggle = true;
        self.toggled = toggled;
        self
    }

    /// The worst of what the action's subject found, marked after its label.
    pub(super) fn problem(mut self, problem: Option<Problem>) -> Self {
        self.problem = problem;
        self
    }

    /// Why a disabled action cannot be taken, shown on hover.
    pub(super) fn disabled_reason(mut self, reason: &'a str) -> Self {
        self.disabled_reason = Some(reason);
        self
    }

    /// What the action is called.
    pub(super) const fn label(&self) -> &'a str {
        self.label
    }

    fn button(&self) -> Button<'a> {
        let button = Button::new(self.label)
            .enabled(self.enabled)
            .problem(self.problem);
        let button = if self.checks.is_some() {
            button.menu()
        } else {
            button
        };
        if self.toggle {
            button.selected(self.toggled)
        } else {
            button
        }
    }
}

/// What a toolbar's run selector chooses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum RunRole {
    /// The run the page reads, offered only when there is a choice to make.
    #[default]
    Read,
    /// The run the page reads against, offered whenever there is one: the
    /// selector is where the reader sees which it is, and changes it.
    Reference,
    /// The point the page states, offered only when there is a choice to
    /// make.
    Point,
    /// The set of trials the page states, a campaign at a point, offered
    /// only when there is a choice to make.
    Campaign,
}

impl RunRole {
    /// The selector's name, and what it says with nothing chosen.
    const fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Read => ("Run", "No run selected"),
            Self::Reference => ("Reference", "No reference"),
            Self::Point => ("Point", "No point selected"),
            Self::Campaign => ("Campaign", "No campaign selected"),
        }
    }
}

/// What a page's toolbar select chooses among, and the one chosen: the runs
/// a page could read, the run it reads against, or the point it states.
#[derive(Debug, Clone, Default)]
pub(super) struct RunChoice {
    /// Each candidate's index (a retained run, or a point of the run) and its
    /// label.
    pub(super) candidates: Vec<(usize, String)>,
    /// What the open list says of each candidate beside its label, dim at
    /// the row's end; empty where the labels say it all. With details the
    /// selector is only as wide as the label it shows.
    pub(super) details: Vec<String>,
    pub(super) selected: Option<usize>,
    /// The name of the run the page reads against, while there is one. The
    /// open list then starts with the row that gives it up, and the selector
    /// says this name where that run is none of the candidates.
    pub(super) held: Option<String>,
    pub(super) role: RunRole,
}

impl RunChoice {
    /// Whether the toolbar shows a selector at all: for the run a page
    /// reads, only when there is a choice to make; for its reference,
    /// whenever there is a run to choose or one to give up.
    pub(super) fn offers_choice(&self) -> bool {
        match self.role {
            RunRole::Read | RunRole::Point | RunRole::Campaign => self.candidates.len() > 1,
            RunRole::Reference => !self.candidates.is_empty() || self.held.is_some(),
        }
    }
}

/// The project's tests, where it has more than one: the one the page states,
/// and the others a press opens.
#[derive(Debug, Clone, Default)]
pub(super) struct TestChoice {
    names: Vec<String>,
    ids: Vec<crate::product::SimulationPlanId>,
    open: usize,
}

impl TestChoice {
    /// `model`'s tests in the tests list's order; `None` where there is one,
    /// which needs no naming.
    pub(super) fn of(model: &crate::workbench::app_state::Model) -> Option<Self> {
        let setup = &model.sim_setup;
        let shown = setup.stable_analysis_plan().ok()?.id();
        let mut choice = Self::default();
        for id in setup.plan_order() {
            if let Some(name) = setup.plan_name(id) {
                if id == shown {
                    choice.open = choice.ids.len();
                }
                choice.names.push(name.to_string());
                choice.ids.push(id);
            }
        }
        (choice.ids.len() > 1).then_some(choice)
    }

    fn open_name(&self) -> &str {
        self.names.get(self.open).map_or("", String::as_str)
    }

    /// The test in row `row` of the menu, unless it is open already.
    fn picked(&self, row: usize) -> Option<crate::product::SimulationPlanId> {
        self.ids.get(row).copied().filter(|_| row != self.open)
    }
}

fn picked_test_id() -> egui::Id {
    egui::Id::new("verify.toolbar.picked_test")
}

/// The test the reader picked in the toolbar just drawn. It is opened once
/// the page is drawn, for the page reads the open one to its end.
pub(super) fn take_picked_test(ctx: &egui::Context) -> Option<crate::product::SimulationPlanId> {
    ctx.data_mut(|data| data.remove_temp(picked_test_id()))
}

/// What the reader did on the toolbar this frame.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ToolbarOutput {
    /// Index of the clicked action, on the row or in the More menu.
    pub(super) action: Option<usize>,
    /// Retained-run index the reader picked.
    pub(super) run: Option<usize>,
    /// The reader picked the row that gives the held run up.
    pub(super) no_run: bool,
    /// The view the reader chose.
    pub(super) view: Option<usize>,
    /// The row the reader pressed in an action's menu: the action's index,
    /// then the row's.
    pub(super) checked: Option<(usize, usize)>,
    /// The reader pressed the button after the summary's words.
    pub(super) summary_action: bool,
}

/// The views a page shows its data in, as one segmented group before its
/// actions: their names, and the one shown.
#[derive(Debug, Clone, Copy)]
pub(super) struct ToolbarViews<'a> {
    pub(super) names: &'a [&'a str],
    pub(super) shown: usize,
}

/// One page's toolbar.
pub(super) struct PageToolbar<'a> {
    pub(super) title: &'a str,
    /// The test the page states, after its title, where there are several.
    pub(super) tests: Option<TestChoice>,
    pub(super) runs: &'a RunChoice,
    pub(super) summary: Option<Summary>,
    pub(super) actions: &'a [ToolbarAction<'a>],
    pub(super) views: Option<ToolbarViews<'a>>,
}

/// What each part of the row would take at its own width.
#[derive(Debug, Clone)]
struct Wants<'w> {
    /// The whole row, insets included.
    row: f32,
    title: f32,
    /// The run selector saying each of its choices whole, when there is one.
    selector: Option<f32>,
    /// The least the run selector takes.
    selector_least: f32,
    /// The summary's words and mark, when there is a summary.
    summary: Option<f32>,
    actions: &'w [f32],
    /// The More button.
    more: f32,
    /// The views' segmented group, which never folds.
    views: f32,
}

/// How the row is shared out.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    /// Width the title is given: its own, unless nothing else fits.
    title: f32,
    /// Width of the run selector, when there is one.
    selector: f32,
    /// How many leading actions stand on the row; the rest fold behind More.
    shown: usize,
    /// Width of the actions and More, with the gap before them.
    actions: f32,
    /// Whether the summary stays on the row rather than its own line.
    summary_inline: bool,
}

/// Share the row out: every action and the summary when they fit, with the
/// run selector at its own width or else at its least; else the trailing
/// actions fold behind More; else the summary takes a line of
/// its own and the actions refit beside the title; else the title elides.
fn plan(wants: &Wants<'_>) -> Plan {
    let room = (wants.row - 2.0 * TABLE_EDGE_INSET).max(0.0);
    let least = wants.selector.map_or(0.0, |_| wants.selector_least);
    let gap = wants.selector.map_or(0.0, |_| GROUP_GAP);
    let count = wants.actions.len();
    let block = |shown: usize| {
        let standing: f32 = wants.actions[..shown].iter().sum();
        let (items, more) = if shown == count {
            (count, 0.0)
        } else {
            (shown + 1, wants.more)
        };
        let views = usize::from(wants.views > 0.0);
        if items + views == 0 {
            0.0
        } else {
            GROUP_GAP + wants.views + standing + more + ACTION_GAP * (items + views - 1) as f32
        }
    };
    let summary = wants
        .summary
        .map_or(0.0, |words| GROUP_GAP + words.min(SUMMARY_MIN_W));
    let whole = wants
        .selector
        .map_or(0.0, |whole| whole.clamp(least, RUN_SELECT_MAX_W));
    let selector = if wants.title + gap + whole + summary + block(count) <= room {
        whole
    } else {
        least
    };
    let lead = wants.title + gap + selector;
    for (summary_room, summary_inline) in [(summary, true), (0.0, wants.summary.is_none())] {
        if let Some(shown) = (0..=count)
            .rev()
            .find(|shown| lead + summary_room + block(*shown) <= room)
        {
            return Plan {
                title: wants.title,
                selector,
                shown,
                actions: block(shown),
                summary_inline,
            };
        }
    }
    Plan {
        title: (room - gap - selector - block(0)).clamp(0.0, wants.title),
        selector,
        shown: 0,
        actions: block(0),
        summary_inline: wants.summary.is_none(),
    }
}

impl PageToolbar<'_> {
    pub(super) fn show(self, ui: &mut Ui) -> ToolbarOutput {
        let t = Tokens::get(ui.ctx());
        let mut output = ToolbarOutput::default();
        let visible = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        let width = visible.width().max(1.0);
        let title_font = theme::sans(tokens::FS_2, FontWeight::SemiBold);
        let title_w = text_width(ui, self.title, &title_font);
        let action_widths = self
            .actions
            .iter()
            .map(|action| action.button().measured_width(ui))
            .collect::<Vec<_>>();
        let summary_font = theme::sans(tokens::FS_1, FontWeight::Regular);
        let views_w = self
            .views
            .map_or(0.0, |views| segmented_natural_width(ui, views.names));
        let (name, nothing_chosen) = self.runs.role.words();
        let gives_up = usize::from(self.runs.held.is_some());
        let options = if self.runs.offers_choice() {
            std::iter::repeat_n(nothing_chosen.to_owned(), gives_up)
                .chain(self.runs.candidates.iter().map(|(_, label)| label.clone()))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let chosen = self
            .runs
            .candidates
            .iter()
            .find(|(index, _)| Some(*index) == self.runs.selected)
            .map(|(_, label)| label.as_str())
            .or(self.runs.held.as_deref())
            .unwrap_or(nothing_chosen);
        let detailed = !self.runs.details.is_empty() || gives_up > 0;
        let selector = (!options.is_empty()).then(|| {
            if detailed {
                select_value_width(ui, chosen)
            } else {
                select_width(ui, &options)
            }
        });
        // The test's name stands with the title: the two keep their room
        // together, and the title gives way before it.
        let test_w = self.tests.as_ref().map_or(0.0, |tests| {
            select_value_width(ui, tests.open_name()).min(TEST_SELECT_MAX_W)
        });
        let test_block = if self.tests.is_some() {
            TITLE_TEST_GAP + test_w
        } else {
            0.0
        };
        let plan = plan(&Wants {
            row: width,
            title: title_w + test_block,
            selector,
            selector_least: match selector {
                Some(whole) if detailed => whole.min(RUN_SELECT_W),
                _ => RUN_SELECT_W,
            },
            summary: self
                .summary
                .as_ref()
                .map(|summary| summary.width(ui, &summary_font)),
            actions: &action_widths,
            more: more_button().measured_width(ui),
            views: views_w,
        });
        let wrapped = self.summary.is_some() && !plan.summary_inline;
        let height = TOOLBAR_H + if wrapped { SUMMARY_LINE_H } else { 0.0 };
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let row = Rect::from_min_size(rect.min, vec2(width, TOOLBAR_H));
        #[cfg(any(test, feature = "test-support"))]
        super::raster::probe(ui, "toolbar", rect);
        ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );

        let title_room = (plan.title - test_block).max(0.0);
        let title = ui.painter().layout_no_wrap(
            elide_text(ui, self.title, &title_font, title_room),
            title_font,
            t.color.text,
        );
        let title_rect = Rect::from_min_size(
            pos2(
                row.left() + TABLE_EDGE_INSET,
                row.center().y - title.size().y * 0.5,
            ),
            title.size(),
        );
        #[cfg(any(test, feature = "test-support"))]
        super::raster::probe(ui, "toolbar.title", title_rect);
        let title_response = ui.interact(
            title_rect,
            ui.id().with("verify.toolbar.title"),
            Sense::hover(),
        );
        title_response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), self.title)
        });
        ui.ctx().accesskit_node_builder(title_response.id, |node| {
            node.set_role(egui::accesskit::Role::Heading);
        });
        if title_room < title_w {
            let _ = title_response.on_hover_text(self.title);
        }
        ui.painter().galley(title_rect.min, title, t.color.text);

        let control_h = t.metrics.ctl_h;
        let mut lead_right = row.left() + TABLE_EDGE_INSET + plan.title;
        if let Some(tests) = &self.tests {
            let place = Rect::from_min_size(
                pos2(lead_right - test_w, row.center().y - control_h * 0.5),
                vec2(test_w, control_h),
            );
            #[cfg(any(test, feature = "test-support"))]
            super::raster::probe(ui, "toolbar.test", place);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(place)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let picked = select(
                &mut child,
                "verify.toolbar.test",
                "Test",
                tests.open_name(),
                &tests.names,
                test_w,
            );
            if let Some(id) = picked.and_then(|row| tests.picked(row)) {
                ui.data_mut(|data| data.insert_temp(picked_test_id(), id));
            }
        }
        if !options.is_empty() {
            let select_rect = Rect::from_min_size(
                pos2(lead_right + GROUP_GAP, row.center().y - control_h * 0.5),
                vec2(plan.selector, control_h),
            );
            lead_right = select_rect.right();
            #[cfg(any(test, feature = "test-support"))]
            super::raster::probe(ui, "toolbar.run", select_rect);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(select_rect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            const ID: &str = "verify.toolbar.run";
            let picked = if detailed {
                let details = std::iter::repeat_n(String::new(), gives_up)
                    .chain(self.runs.details.iter().cloned())
                    .collect::<Vec<_>>();
                select_named_with_details(
                    &mut child,
                    ID,
                    name,
                    chosen,
                    &options,
                    &details,
                    plan.selector,
                )
                .picked
            } else {
                select(&mut child, ID, name, chosen, &options, plan.selector)
            };
            match picked.map(|picked| picked.checked_sub(gives_up)) {
                Some(Some(picked)) => {
                    output.run = self.runs.candidates.get(picked).map(|(index, _)| *index);
                }
                Some(None) => output.no_run = true,
                None => {}
            }
        }

        // The actions, right to left: More last on the row, then the ones
        // that stand.
        let mut x = row.right() - TABLE_EDGE_INSET;
        let button_rect = |x: f32, width: f32| {
            Rect::from_min_size(
                pos2(x - width, row.center().y - control_h * 0.5),
                vec2(width, control_h),
            )
        };
        if plan.shown < self.actions.len() {
            let more = more_button();
            let place = button_rect(x, more.measured_width(ui));
            x = place.left() - ACTION_GAP;
            let (taken, checked) = self.overflow(ui, place, more, plan.shown);
            output.action = output.action.or(taken);
            output.checked = output.checked.or(checked);
        }
        for (index, (action, action_width)) in self
            .actions
            .iter()
            .zip(&action_widths)
            .enumerate()
            .take(plan.shown)
            .rev()
        {
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(button_rect(x, *action_width))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let response = action.button().show(&mut child);
            #[cfg(any(test, feature = "test-support"))]
            super::raster::probe(ui, "toolbar.action", response.rect);
            let response = match action.disabled_reason {
                Some(reason) => response.on_disabled_hover_text(reason),
                None => response,
            };
            match action.checks {
                Some(rows) => {
                    if let Some(row) = check_menu(ui, &response, rows) {
                        output.checked = Some((index, row));
                    }
                }
                None if response.clicked() => output.action = Some(index),
                None => {}
            }
            x -= action_width + ACTION_GAP;
        }
        if let Some(views) = self.views {
            let place = button_rect(x, views_w);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(place)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let mut shown = views.shown;
            if segmented(
                &mut child,
                "verify.toolbar.views",
                views.names,
                &mut shown,
                SegmentedWidth::Natural,
            ) {
                output.view = Some(shown);
            }
            #[cfg(any(test, feature = "test-support"))]
            super::raster::probe(ui, "toolbar.views", place);
        }

        if let Some(summary) = &self.summary {
            let line = if plan.summary_inline {
                Rect::from_x_y_ranges(
                    lead_right + GROUP_GAP..=row.right() - TABLE_EDGE_INSET - plan.actions,
                    row.y_range(),
                )
            } else {
                Rect::from_x_y_ranges(
                    (rect.left() + TABLE_EDGE_INSET)..=(rect.right() - TABLE_EDGE_INSET),
                    row.bottom()..=rect.bottom(),
                )
            };
            // The longest form of the summary that fits the line whole.
            let fits = |summary: &&Summary| summary.width(ui, &summary_font) <= line.width();
            let summary = std::iter::once(summary)
                .chain(&summary.shorter)
                .find(fits)
                .or(summary.shorter.last())
                .unwrap_or(summary);
            output.summary_action = paint_summary(ui, line, summary);
        }
        output
    }

    /// The More button at `place` and the menu it opens, listing the actions
    /// from `first` on in order. Returns the index of the action taken, and
    /// the row pressed in a folded action's menu.
    fn overflow(
        &self,
        ui: &mut Ui,
        place: Rect,
        more: Button<'_>,
        first: usize,
    ) -> (Option<usize>, Option<(usize, usize)>) {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(place)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let response = more.show(&mut child);
        #[cfg(any(test, feature = "test-support"))]
        super::raster::probe(ui, "toolbar.more", response.rect);
        let height = OVERFLOW_ROW_H;
        let mut taken = None;
        let mut checked = None;
        crate::ui::widgets::menu_popup(&response)
            .width(OVERFLOW_MENU_W)
            .show(|ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                for (index, action) in self.actions.iter().enumerate().skip(first) {
                    if let Some(rows) = action.checks {
                        let _ = menu_button(ui, action.label, |ui| {
                            for (row, mark) in rows.iter().enumerate() {
                                if mark.show(ui).clicked() {
                                    checked = Some((index, row));
                                }
                            }
                        });
                        continue;
                    }
                    let row = overflow_row(ui, action, height);
                    #[cfg(any(test, feature = "test-support"))]
                    super::raster::probe(ui, &format!("toolbar.overflow.{index}"), row.rect);
                    if action.enabled && row.clicked() {
                        taken = Some(index);
                        ui.close();
                    }
                }
            });
        (taken, checked)
    }
}

/// The menu of check rows an action's button opens below it, as wide as its
/// widest row. It closes on a click outside it, and on a row that does not
/// stay open. Returns the row pressed.
fn check_menu(ui: &Ui, button: &egui::Response, rows: &[MenuRow<'_>]) -> Option<usize> {
    let width = rows
        .iter()
        .map(|row| row.width(ui))
        .fold(button.rect.width(), f32::max);
    let mut pressed = None;
    crate::ui::widgets::menu_popup(button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(width)
        .show(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            for (index, row) in rows.iter().enumerate() {
                let shown = row.show(ui);
                #[cfg(any(test, feature = "test-support"))]
                super::raster::probe(ui, &format!("toolbar.check.{index}"), shown.rect);
                if shown.clicked() {
                    pressed = Some(index);
                }
            }
        });
    pressed
}

/// A menu of `actions` at `position`, drawn as the More menu is: a table
/// row's context menu. `open` opens it; it stays open, in memory under `id`,
/// until an action is taken or the reader clicks elsewhere. Returns the
/// index of the action taken.
pub(super) fn action_menu(
    ui: &Ui,
    id: egui::Id,
    position: egui::Pos2,
    open: bool,
    actions: &[ToolbarAction<'_>],
) -> Option<usize> {
    let height = OVERFLOW_ROW_H;
    let mut taken = None;
    // Over the page it opens from, so a greyed row says why under the
    // pointer.
    crate::ui::widgets::menu_popup_at(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .width(OVERFLOW_MENU_W)
    .show(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        for (index, action) in actions.iter().enumerate() {
            let row = overflow_row(ui, action, height);
            #[cfg(any(test, feature = "test-support"))]
            super::raster::probe(ui, &format!("menu.{index}"), row.rect);
            if action.enabled && row.clicked() {
                taken = Some(index);
                ui.close();
            }
        }
    });
    taken
}

fn more_button() -> Button<'static> {
    Button::new(MORE_LABEL)
        .menu()
        .accessible_label(MORE_ACCESSIBLE_LABEL)
}

/// The width `text` takes in `font` on one line.
fn text_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
        .size()
        .x
}

/// One folded action in the More menu: a check when it is latched on, its
/// label, faint and with its reason on hover when it cannot be taken.
fn overflow_row(ui: &mut Ui, action: &ToolbarAction<'_>, height: f32) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), height),
        if action.enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            action.enabled,
            action.toggled,
            action.label,
        )
    });
    if action.enabled && (response.hovered() || response.is_pointer_button_down_on()) {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
    }
    let ink = if action.enabled {
        t.color.text
    } else {
        t.color.text_faint
    };
    if action.toggled {
        let check = Rect::from_center_size(
            pos2(rect.left() + CHECK_ROOM * 0.5, rect.center().y),
            egui::Vec2::splat(CHECK_SIDE),
        );
        #[cfg(any(test, feature = "test-support"))]
        super::raster::probe(ui, "toolbar.overflow.check", check);
        Icon::Check.paint(ui.painter(), check, ink);
    }
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let words = elide_text(
        ui,
        action.label,
        &font,
        (rect.width() - CHECK_ROOM - TABLE_EDGE_INSET).max(0.0),
    );
    ui.painter().text(
        pos2(rect.left() + CHECK_ROOM, rect.center().y),
        egui::Align2::LEFT_CENTER,
        words,
        font,
        ink,
    );
    theme::paint_focus_ring(ui, &response, rect);
    match action.disabled_reason {
        Some(reason) => response.on_disabled_hover_text(reason),
        None => response,
    }
}

/// Paint the summary on its line: the problem's mark, if any, then the
/// words, elided to the line with the whole text on hover.
fn paint_summary(ui: &mut Ui, line: Rect, summary: &Summary) -> bool {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let mark_room = summary.mark_room();
    let button = summary.action.map(|label| {
        let button = Button::new(label);
        let width = button.measured_width(ui);
        (button, width)
    });
    let room = (line.width()
        - mark_room
        - button
            .as_ref()
            .map_or(0.0, |(_, width)| SUMMARY_ACTION_GAP + width))
    .max(0.0);
    let elided = text_width(ui, &summary.text, &font) > room;
    let galley = if elided || summary.runs.is_empty() {
        let words = elide_text(ui, &summary.text, &font, room);
        ui.painter().layout_no_wrap(words, font, t.color.text_dim)
    } else {
        let mut job = egui::text::LayoutJob::default();
        for (words, ink) in &summary.runs {
            let color = match ink {
                SummaryInk::Words => t.color.text_dim,
                SummaryInk::Figure => t.color.text,
                SummaryInk::Failing => t.color.err,
            };
            job.append(words, 0.0, egui::TextFormat::simple(font.clone(), color));
        }
        ui.painter().layout_job(job)
    };
    let text_rect = Rect::from_min_size(
        pos2(
            line.left() + mark_room,
            line.center().y - galley.size().y * 0.5,
        ),
        galley.size(),
    );
    let response = ui.interact(
        text_rect,
        ui.id().with("verify.toolbar.summary"),
        Sense::hover(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            ui.is_enabled(),
            summary.problem.map_or_else(
                || summary.text.clone(),
                |problem| problem.announce(&summary.text),
            ),
        )
    });
    if elided {
        let _ = response.on_hover_text(&summary.text);
    }
    #[cfg(any(test, feature = "test-support"))]
    super::raster::probe(ui, "toolbar.summary", text_rect);
    if let Some(problem) = summary.problem {
        paint_problem_mark(
            ui.painter(),
            Rect::from_center_size(
                pos2(line.left() + MARK_SIDE * 0.5, line.center().y),
                egui::Vec2::splat(MARK_SIDE),
            ),
            problem,
        );
    }
    ui.painter().galley(text_rect.min, galley, t.color.text_dim);
    let Some((button, width)) = button else {
        return false;
    };
    let control_h = t.metrics.ctl_h;
    let place = Rect::from_min_size(
        pos2(
            text_rect.right() + SUMMARY_ACTION_GAP,
            line.center().y - control_h * 0.5,
        ),
        vec2(width, control_h),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(place)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    button.show(&mut child).clicked()
}

/// A page's empty state: one neutral line saying what produces data, and the
/// action that produces it when the toolbar does not already carry it.
/// Text too long for the line is read whole under the pointer. Returns
/// whether the action was clicked.
pub(super) fn empty_line(ui: &mut Ui, text: &str, action: Option<&str>) -> bool {
    let t = Tokens::get(ui.ctx());
    let visible = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    let width = visible.width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, EMPTY_LINE_H), Sense::hover());
    #[cfg(any(test, feature = "test-support"))]
    super::raster::probe(ui, "empty", rect);
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let button_width = action.map_or(0.0, |label| Button::new(label).measured_width(ui) + 12.0);
    let words = elide_text(
        ui,
        text,
        &font,
        (width - 2.0 * TABLE_EDGE_INSET - button_width).max(0.0),
    );
    let cut = words != text;
    let galley = ui.painter().layout_no_wrap(words, font, t.color.text_dim);
    let text_rect = Rect::from_min_size(
        pos2(
            rect.left() + TABLE_EDGE_INSET,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley.size(),
    );
    #[cfg(any(test, feature = "test-support"))]
    super::raster::probe(ui, "empty.text", text_rect);
    let response = ui.interact(text_rect, ui.id().with("verify.empty"), Sense::hover());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    if cut {
        let _ = response.on_hover_text(text);
    }
    let text_right = text_rect.right();
    ui.painter().galley(text_rect.min, galley, t.color.text_dim);
    let Some(label) = action else {
        return false;
    };
    let control_h = t.metrics.ctl_h;
    let button = Button::new(label);
    let button_rect = Rect::from_min_size(
        pos2(text_right + 12.0, rect.center().y - control_h * 0.5),
        vec2(button.measured_width(ui), control_h),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(button_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    button.show(&mut child).clicked()
}
