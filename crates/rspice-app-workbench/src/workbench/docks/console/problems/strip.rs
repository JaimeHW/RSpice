//! The filter strip: what the grid is narrowed to, and what each control
//! would list if the reader moved it.
//!
//! Every count printed here is the count of rows that control would list with
//! every *other* control exactly where it stands. That is the only definition
//! under which the numbers stay true as the reader works: a severity count
//! taken over the whole list would promise rows that the producer filter beside
//! it then withholds.
//!
//! Errors, warnings and info keep their controls whatever their counts, unlit
//! at none, so the line stands still as findings come and go. Critical
//! findings, hints and waived findings are rare, and earn a control when there
//! are some or when they are switched off, because a reader who hid them has
//! to be able to find them again.
//!
//! The strip is one line. Where every control fits on it at the width it needs
//! to say its longest choice whole, the controls stand there. Where they do
//! not, both choices fold into one Filters menu, and the toggles too where
//! they do not fit beside it, so no control prints a cut word.
//!
//! The line is one height and one size of type: every control stands at the
//! kit's compact control height, centred on the line, and prints in the
//! chips' face, so a choice, the filter's hint and a toggle read alike. The
//! toggles stand in one group, each led by its severity's mark, so the marks
//! are the only colour on the line.

use egui::{Align, Layout, PopupCloseBehavior, Ui};

use super::super::CONSOLE_COLUMN_GAP;
use super::arrange::Tally;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Button, GroupToggle, StatusMark, compact_height, compact_select_mono_width,
    compact_select_mono_with_response, menu_button, toggle_group, toggle_group_width,
};
use crate::workbench::app_state::diagnostic_store::DiagnosticLevel;
use crate::workbench::state::problems_view::{ProblemGrouping, ProblemsView};

/// What the producer control says when the grid is narrowed to none.
const EVERY_PRODUCER: &str = "All producers";

/// What the text filter says while it is empty: what it matches.
const FILTER_HINT: &str = "rule, subject, message";

/// What the menu the strip folds into says.
const FILTERS: &str = "Filters";

/// The text filter's margin around its text: egui's own, stated, because the
/// field's width is reckoned from it.
const FILTER_MARGIN: egui::Margin = egui::Margin::symmetric(4, 2);

/// The space between two controls on the strip's line.
const CONTROL_GAP: f32 = 6.0;

/// The space between the strip's line and the line under it.
const LINE_GAP: f32 = 4.0;

#[derive(Clone, Copy)]
enum Switch {
    Severity(DiagnosticLevel),
    Waived,
}

impl Switch {
    fn flip(self, view: &mut ProblemsView) {
        match self {
            Self::Severity(level) => view.severities.toggle(level),
            Self::Waived => view.waived = !view.waived,
        }
    }
}

/// Every control of the strip, what it says, and how wide it stands.
///
/// Both choices stand at the width of the longest thing they can say, the
/// producers whether or not they have reported. A choice is measured in the
/// face it prints in, so none prints a cut word, and neither picking one nor a
/// new finding moves the controls beside it.
struct Controls {
    /// The toggles, each with what pressing it switches.
    toggles: Vec<GroupToggle>,
    switches: Vec<Switch>,
    toggles_width: f32,
    /// Every producer choice: none first, then each producer present.
    producers: Vec<String>,
    /// The producer choice standing, spelled the way the list spells it.
    producer: String,
    producer_width: f32,
    groupings: Vec<String>,
    grouping_width: f32,
    /// The hint whole, inside the field's margins, with a character to spare
    /// for the caret.
    field_width: f32,
}

impl Controls {
    fn measure(ui: &Ui, view: &ProblemsView, tally: &Tally) -> Self {
        let color = Tokens::get(ui.ctx()).color;
        let (mut toggles, mut switches): (Vec<GroupToggle>, Vec<Switch>) = DiagnosticLevel::ALL
            .into_iter()
            .filter_map(|level| {
                let count = tally.severity(level);
                let listed = view.severities.lists(level);
                let (mark, words, stands) = match level {
                    DiagnosticLevel::Critical => {
                        ((StatusMark::Failure, color.err), ["Critical"; 2], false)
                    }
                    DiagnosticLevel::Error => {
                        ((StatusMark::Failure, color.err), ["Error", "Errors"], true)
                    }
                    DiagnosticLevel::Warning => (
                        (StatusMark::Warning, color.warn),
                        ["Warning", "Warnings"],
                        true,
                    ),
                    DiagnosticLevel::Info => ((StatusMark::Info, color.info), ["Info"; 2], true),
                    DiagnosticLevel::Hint => {
                        ((StatusMark::Info, color.text_dim), ["Hint", "Hints"], false)
                    }
                };
                (stands || count > 0 || !listed).then_some((
                    GroupToggle {
                        mark: Some(mark),
                        count,
                        words,
                        on: listed,
                    },
                    Switch::Severity(level),
                ))
            })
            .unzip();
        if tally.waived > 0 || !view.waived {
            toggles.push(GroupToggle {
                mark: None,
                count: tally.waived,
                words: ["Waived"; 2],
                on: view.waived,
            });
            switches.push(Switch::Waived);
        }
        let toggles_width = toggle_group_width(ui, &toggles);

        let mut producers = Vec::with_capacity(tally.producers.len() + 1);
        producers.push(EVERY_PRODUCER.to_owned());
        producers.extend(
            tally
                .producers
                .iter()
                .map(|(producer, count)| format!("{} {count}", super::producer_name(producer))),
        );
        // The field shows the option the reader picked, spelled the way the
        // list spells it, so the open list has something to match it against.
        let producer = view.producer.as_deref().map_or_else(
            || EVERY_PRODUCER.to_owned(),
            |producer| {
                tally
                    .producers
                    .iter()
                    .find(|(listed, _)| *listed == producer)
                    .map_or_else(
                        || super::producer_name(producer).into_owned(),
                        |(listed, count)| format!("{} {count}", super::producer_name(listed)),
                    )
            },
        );
        let groupings: Vec<String> = ProblemGrouping::ALL
            .iter()
            .map(|grouping| grouping.label().to_owned())
            .collect();
        let mut widest = (super::PRODUCERS.iter())
            .map(|(_, name)| format!("{name} 00"))
            .collect::<Vec<_>>();
        widest.extend(producers.iter().cloned());
        widest.push(producer.clone());
        let producer_width = compact_select_mono_width(ui, &widest);
        let grouping_width = compact_select_mono_width(ui, &groupings);

        let hint = ui
            .painter()
            .layout_no_wrap(
                format!("{FILTER_HINT}M"),
                theme::chip_mono(),
                egui::Color32::PLACEHOLDER,
            )
            .size()
            .x;
        Self {
            toggles,
            switches,
            toggles_width,
            producers,
            producer,
            producer_width,
            groupings,
            grouping_width,
            field_width: hint.ceil() + FILTER_MARGIN.sum().x,
        }
    }

    /// How wide the strip's line is with every control standing on it.
    fn line_width(&self) -> f32 {
        self.toggles_width
            + self.producer_width
            + self.field_width
            + self.grouping_width
            + CONTROL_GAP * 3.0
    }
}

/// Draw the strip, editing the reading position it is drawn from: every
/// control on one line where they all fit whole, else the choices, and where
/// it takes that the toggles, in one Filters menu beside the text filter.
pub(super) fn filter_strip(ui: &mut Ui, view: &mut ProblemsView, tally: &Tally) {
    let controls = Controls::measure(ui, view, tally);
    let room = ui.available_width();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = CONTROL_GAP;
        if controls.line_width() <= room {
            toggles(ui, view, &controls);
            producer_select(ui, view, tally, &controls);
            text_filter(ui, view, controls.field_width);
            grouping_select(ui, view, &controls);
        } else {
            let folded = filters_button().measured_width(ui) + controls.field_width + CONTROL_GAP;
            let toggles_stand = controls.toggles_width + CONTROL_GAP + folded <= room;
            if toggles_stand {
                toggles(ui, view, &controls);
            }
            filters_menu(ui, view, tally, &controls, !toggles_stand);
            text_filter(ui, view, controls.field_width);
        }
    });
}

fn toggles(ui: &mut Ui, view: &mut ProblemsView, controls: &Controls) {
    if let Some(pressed) = toggle_group(ui, "workbench.problems.severity", &controls.toggles) {
        controls.switches[pressed].flip(view);
    }
}

fn producer_select(ui: &mut Ui, view: &mut ProblemsView, tally: &Tally, controls: &Controls) {
    let picked = compact_select_mono_with_response(
        ui,
        "workbench.problems.producer",
        "Producer",
        &controls.producer,
        &controls.producers,
        controls.producer_width,
    )
    .picked;
    if let Some(picked) = picked {
        view.producer = producer_at(tally, picked);
    }
}

fn grouping_select(ui: &mut Ui, view: &mut ProblemsView, controls: &Controls) {
    let picked = compact_select_mono_with_response(
        ui,
        "workbench.problems.grouping",
        "Grouping",
        view.grouping.label(),
        &controls.groupings,
        controls.grouping_width,
    )
    .picked;
    if let Some(picked) = picked
        && let Some(grouping) = ProblemGrouping::ALL.get(picked)
    {
        view.grouping = *grouping;
    }
}

/// The producer the `picked` choice narrows to: none for the first.
fn producer_at(tally: &Tally, picked: usize) -> Option<String> {
    picked
        .checked_sub(1)
        .and_then(|index| tally.producers.get(index))
        .map(|(producer, _)| producer.clone())
}

/// The text filter, in the face and well of the Console's find field: as
/// tall as the line's other controls, its text and its hint in their face.
fn text_filter(ui: &mut Ui, view: &mut ProblemsView, width: f32) {
    let height = compact_height(&Tokens::get(ui.ctx()).metrics);
    let response = ui.add_sized(
        [width, height],
        egui::TextEdit::singleline(&mut view.text)
            .id(egui::Id::new("workbench.problems.text"))
            .hint_text(egui::RichText::new(FILTER_HINT).font(theme::chip_mono()))
            .margin(FILTER_MARGIN)
            .vertical_align(egui::Align::Center)
            .font(theme::chip_mono()),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label("Filter findings by text");
    });
}

/// The menu's button: the kit's compact menu button, printing in the chips'
/// face, so the folded line is as tall and as set as the whole one.
fn filters_button() -> Button<'static> {
    Button::new(FILTERS).compact().menu().mono()
}

/// The menu the strip folds into: the toggles on a line of their own where
/// it has them (`with_toggles`), then the producer and the grouping, each a
/// submenu of its choices. It stays open while the reader works through it,
/// as the line does, and closes on a press outside it.
fn filters_menu(
    ui: &mut Ui,
    view: &mut ProblemsView,
    tally: &Tally,
    controls: &Controls,
    with_toggles: bool,
) {
    let button = filters_button().show(ui);
    // The popup hands its close behaviour and the kit's menu style on to
    // every submenu inside it.
    let _ = crate::ui::widgets::menu_popup(&button)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            if with_toggles {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = CONTROL_GAP;
                    toggles(ui, view, controls);
                });
                ui.separator();
            }
            menu_button(ui, "Producer", |ui| {
                for (index, choice) in controls.producers.iter().enumerate() {
                    let row = ui.add(egui::Button::selectable(
                        *choice == controls.producer,
                        egui::RichText::new(choice).font(theme::chip_mono()),
                    ));
                    if row.clicked() {
                        view.producer = producer_at(tally, index);
                    }
                }
            });
            menu_button(ui, "Grouping", |ui| {
                for (grouping, choice) in ProblemGrouping::ALL.iter().zip(&controls.groupings) {
                    let row = ui.add(egui::Button::selectable(
                        view.grouping == *grouping,
                        egui::RichText::new(choice).font(theme::chip_mono()),
                    ));
                    if row.clicked() {
                        view.grouping = *grouping;
                    }
                }
            });
        });
}

/// What the strip says about a list the filters have emptied, and the control
/// that undoes it. A page that said only "no findings" here would be claiming
/// the design is clean when the reader had hidden what is wrong with it.
///
/// It is the toolbar's last line, as far under the controls as their own
/// lines are apart.
pub(super) fn filtered_out(ui: &mut Ui, listed: usize, total: usize) -> bool {
    let tokens = Tokens::get(ui.ctx());
    let mut cleared = false;
    ui.add_space(LINE_GAP);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = CONSOLE_COLUMN_GAP;
        ui.label(
            egui::RichText::new(format!(
                "{listed} of {total} finding{} listed",
                if total == 1 { "" } else { "s" }
            ))
            .font(theme::mono(tokens::FS_0, FontWeight::Medium))
            .color(tokens.color.text_dim),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let clear = ui.button("List everything");
            clear.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    "Clear every Problems filter",
                )
            });
            cleared = clear.clicked();
        });
    });
    cleared
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// Findings at every rung, some waived, from two producers.
    fn tally() -> Tally {
        Tally::of(
            [1, 12, 30, 4, 2],
            3,
            vec![
                ("rspice.netlist.parser".to_owned(), 41),
                ("rspice.design.rules".to_owned(), 8),
            ],
        )
    }

    /// What the strip, drawn alone `width` wide, printed on its last pass.
    struct Drawn {
        texts: Vec<String>,
    }

    impl Drawn {
        fn prints(&self, text: &str) -> bool {
            self.texts.iter().any(|printed| printed == text)
        }
    }

    fn drawn(width: f32) -> Drawn {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let mut view = ProblemsView::default();
        let tally = tally();
        let mut output = None;
        // The first pass loads the faces; the strip is read once it settles.
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 200.0),
                )),
                ..Default::default()
            };
            output = Some(ctx.run_headless(input, |ui| filter_strip(ui, &mut view, &tally)));
        }
        let output = output.expect("a pass ran");
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            texts_of(&clipped.shape, &mut texts);
        }
        Drawn { texts }
    }

    fn texts_of(shape: &egui::Shape, texts: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    texts_of(shape, texts);
                }
            }
            _ => {}
        }
    }

    /// The strip over `tally`, pressed at the middle of the control printing
    /// `label`; what the press left of the reading position.
    fn pressed(tally: &Tally, label: &str) -> ProblemsView {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let mut view = ProblemsView::default();
        let mut pass = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run_headless(input, |ui| filter_strip(ui, &mut view, tally))
        };
        for _ in 0..2 {
            pass(Vec::new());
        }
        let output = pass(Vec::new());
        let pos = (output.shapes.iter())
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label} is not on the line"));
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        pass(vec![egui::Event::PointerMoved(pos), button(true)]);
        pass(vec![button(false)]);
        view
    }

    /// Errors, warnings and info stand whether or not there are any, and one
    /// with none looks off already: pressing it does not hide the next one.
    #[test]
    fn a_count_of_none_stands_and_a_press_on_it_hides_nothing() {
        let none = Tally::of([0; 5], 0, Vec::new());
        for (level, label) in [
            (DiagnosticLevel::Error, "0 Errors"),
            (DiagnosticLevel::Warning, "0 Warnings"),
            (DiagnosticLevel::Info, "0 Info"),
        ] {
            assert!(pressed(&none, label).severities.lists(level), "{label}");
        }
        let one = Tally::of([0, 1, 0, 0, 0], 0, Vec::new());
        assert!(
            !pressed(&one, "1 Error")
                .severities
                .lists(DiagnosticLevel::Error)
        );
    }

    /// Every control on the line prints whole: a choice is as wide as its
    /// longest choice in the face it prints in, not in the smaller face of
    /// the toggles beside it.
    #[test]
    fn every_control_on_the_line_prints_whole() {
        let drawn = drawn(1400.0);
        for whole in ["All producers", "No grouping", FILTER_HINT, "30 Warnings"] {
            assert!(drawn.prints(whole), "{whole} is cut: {:?}", drawn.texts);
        }
        assert!(
            !drawn.texts.iter().any(|text| text.contains('…')),
            "{:?}",
            drawn.texts
        );
        assert!(!drawn.prints(FILTERS), "{:?}", drawn.texts);
    }

    /// A strip too narrow for its line folds the toggles and both choices
    /// into one menu beside the text filter, rather than cutting what any of
    /// them says.
    #[test]
    fn a_strip_too_narrow_for_its_line_folds_its_filters_into_one_menu() {
        let drawn = drawn(560.0);
        assert!(drawn.prints(FILTERS), "{:?}", drawn.texts);
        assert!(drawn.prints(FILTER_HINT), "{:?}", drawn.texts);
        for folded in ["All producers", "No grouping", "30 Warnings"] {
            assert!(!drawn.prints(folded), "{folded} is on the line");
        }
        assert!(
            !drawn.texts.iter().any(|text| text.contains('…')),
            "{:?}",
            drawn.texts
        );
    }
}
