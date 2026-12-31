//! A pane's legend over a stepped run the engine solved: a family whose
//! steps draw as one curve is named once, with one value at the cursor, and
//! parts again where the window shows its steps apart; and the pane's trace
//! list shows, hides and solos curves through the results store.

use egui::{Context, Event, Modifiers, Pos2, RawInput, Rect};
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::workbench::RSpiceApp;
use rspice_app_results::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultViewer,
};
use rspice_app_state::state::AnalysisType;
use rspice_app_state::workbench::workspace::Workspace;

/// A pulse into an RC whose resistor steps through 1k, 2k and 4k. The input
/// is the same at every step; the output is too until the pulse rises at
/// 5 µs, and parts after it.
const DECK: &str = "* stepped rc\n.param r=1k\nV1 in 0 PULSE(0 1 5u 1n 1n 20u 40u)\n\
R1 in out {r}\nC1 out 0 1n\n.tran 50n 10u\n.step param r list 1k 2k 4k\n.probe V(in) V(out)\n.end\n";

/// The Results document over the stepped run, a frame at a time.
struct Desk {
    ctx: Context,
    app: RSpiceApp,
    time: f64,
    /// The transient's place among the run's analyses, and its key.
    analysis: (usize, AnalysisPresentationKey),
    /// Every text the last frame painted, and where.
    texts: Vec<(String, Rect)>,
    /// Every control the last frame named for accessibility, and where.
    named: Vec<(String, Rect)>,
}

impl Desk {
    fn new() -> Self {
        let ctx = Context::default();
        ctx.enable_accesskit();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let run = rspice_app_runs::simulation::controller::test_execution::run_manual_batch(DECK);
        let index = run
            .analyses
            .iter()
            .position(|analysis| analysis.analysis_type == AnalysisType::Transient)
            .expect("the stepped transient");
        let key = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[index]);
        app.state.model.simulation.retained.runs = vec![run].into();
        assert!(app.state.model.simulation.select_run(0));
        assert!(app.state.model.simulation.select_analysis(index));
        app.state.workbench.activate(Workspace::Results);
        app.state.results.results.session.viewer = ResultViewer::Waves;
        let mut desk = Self {
            ctx,
            app,
            time: 0.0,
            analysis: (index, key),
            texts: Vec::new(),
            named: Vec::new(),
        };
        desk.settle();
        desk
    }

    fn frame(&mut self, mut events: Vec<Event>, modifiers: Modifiers) {
        self.time += 0.1;
        let app = &mut self.app;
        events.insert(0, egui::Event::ModifiersChanged(modifiers));
        let output = self.ctx.run_headless(
            RawInput {
                events,
                focused: true,
                time: Some(self.time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1600.0, 900.0))),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    super::with_surface_parts(app, |state, controller| {
                        rspice_app_results::workbench::documents::result_document::show(
                            ui, state, controller,
                        );
                    });
                });
            },
        );
        self.texts = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    Rect::from_min_size(text.pos, text.galley.size()),
                )),
                _ => None,
            })
            .collect();
        self.named = output
            .platform_output
            .accesskit_update
            .iter()
            .flat_map(|update| update.nodes.iter())
            .filter_map(|(_, node)| {
                let bounds = node.bounds()?;
                Some((
                    node.label()?.to_owned(),
                    Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                ))
            })
            .collect();
    }

    /// Frames enough for the plot to find what coincides and the legend to
    /// name it.
    fn settle(&mut self) {
        for _ in 0..4 {
            self.frame(Vec::new(), Modifiers::NONE);
        }
    }

    /// A press and release at `at` with `modifiers` held.
    fn click_at(&mut self, at: Pos2, modifiers: Modifiers) {
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        };
        self.frame(vec![Event::PointerMoved(at)], modifiers);
        self.frame(vec![button(true)], modifiers);
        self.frame(vec![button(false)], modifiers);
        self.settle();
    }

    /// The last text painted as `text` pressed at its middle: the popup's,
    /// drawn over the page, before the page's own.
    fn press(&mut self, text: &str, modifiers: Modifiers) {
        let rect = self
            .texts
            .iter()
            .rev()
            .find(|(painted, _)| painted == text)
            .unwrap_or_else(|| panic!("no {text:?} among {:?}", self.words()))
            .1;
        self.click_at(rect.center(), modifiers);
    }

    /// The control named `name` pressed at its middle.
    fn press_named(&mut self, name: &str) {
        let rect = self
            .named
            .iter()
            .find(|(named, _)| named == name)
            .unwrap_or_else(|| {
                let names: Vec<&str> = self.named.iter().map(|(named, _)| named.as_str()).collect();
                panic!("no control named {name:?} among {names:?}")
            })
            .1;
        self.click_at(rect.center(), Modifiers::NONE);
    }

    fn words(&self) -> Vec<&str> {
        self.texts.iter().map(|(text, _)| text.as_str()).collect()
    }

    /// The painted texts that `wanted` accepts.
    fn painted(&self, wanted: impl Fn(&str) -> bool) -> usize {
        self.texts.iter().filter(|(text, _)| wanted(text)).count()
    }

    /// The legend's entries for `family` the same at all three steps,
    /// each named in full.
    fn named_once(&self, family: &str) -> usize {
        let entry = format!("{family} \u{b7} same at all 3 ");
        self.painted(|text| text.starts_with(&entry))
    }

    /// The window of the transient's first pane set, or let go with `None`.
    fn window(&mut self, x: Option<(f64, f64)>) {
        let key = self.analysis.1;
        self.app
            .state
            .results
            .results
            .session
            .analysis_plot_view_pane_mut(ResultViewer::Waves, key, 0)
            .x = x;
        self.settle();
    }
}

/// The input is the same at all three steps: the legend names it once, and
/// cursor A reads one value of it. The output parts after the pulse and
/// keeps a chip for each step.
#[test]
fn a_family_alike_at_every_step_is_one_entry_with_one_value() {
    let mut desk = Desk::new();
    assert_eq!(
        desk.named_once("IN"),
        1,
        "the input named once: {:?}",
        desk.words()
    );
    assert_eq!(desk.named_once("OUT"), 0);

    // Cursor A at 7.5 µs: the input reads 1 V once, the output one value a
    // step.
    let session = &mut desk.app.state.results.results.session;
    session.cursors.a = Some(7.5e-6);
    session.cursor_strip = Some(desk.analysis.0);
    desk.settle();
    assert_eq!(
        desk.painted(|text| text.starts_with("IN · ") && text.ends_with("1.000 V")),
        1,
        "one legend value for the input: {:?}",
        desk.words()
    );
    assert_eq!(
        desk.painted(|text| text == "1.000 V"),
        1,
        "one cursor value for the input"
    );
    for step in ["1k ", "2k ", "4k "] {
        assert_eq!(
            desk.painted(|text| {
                text.starts_with("OUT \u{b7} ") && text.contains(step) && text.ends_with(" mV")
            }),
            1,
            "a value for the output's {step}step: {:?}",
            desk.words()
        );
    }
}

/// Zoomed in before the pulse, the output's steps are one curve and one
/// entry; let go, they part again into a chip each.
#[test]
fn zooming_where_the_steps_part_splits_the_entry_and_back_joins_it() {
    let mut desk = Desk::new();
    assert_eq!(desk.named_once("OUT"), 0);
    desk.window(Some((0.0, 4e-6)));
    assert_eq!(
        desk.named_once("OUT"),
        1,
        "before the pulse the output is the same at every step: {:?}",
        desk.words()
    );
    desk.window(None);
    assert_eq!(
        desk.named_once("OUT"),
        0,
        "the whole window shows the steps apart: {:?}",
        desk.words()
    );
}

/// The trace list's Hide all, Show all, Alt+click to solo and a family's
/// tick each act on the store, the next frame's list reading them back in
/// its family line's count.
#[test]
fn the_trace_list_hides_shows_and_solos_through_the_store() {
    let mut desk = Desk::new();
    // A row that names every curve has no box at its end; hiding the input
    // from its swatch brings the box, which opens every curve of the pane:
    // the input once, the output's three steps.
    let has_box = |desk: &Desk| {
        desk.named
            .iter()
            .any(|(name, _)| name == "Curves of the V pane")
    };
    assert!(!has_box(&desk), "every curve is on the row");
    // The input's one entry stands for its three steps, its swatch named
    // after the first and hiding all three.
    desk.press_named("Toggle IN \u{b7} r=1k visibility");
    assert!(has_box(&desk), "a hidden curve waits behind the box");
    desk.press_named("Curves of the V pane");
    let shown = |desk: &Desk, count: &str| desk.painted(|text| text == count);
    assert_eq!(shown(&desk, "3 of 3"), 1, "{:?}", desk.words());

    // Alt+click on one step of the output shows that step alone, and Show
    // all every curve again.
    desk.press("r = 2k", Modifiers::ALT);
    assert_eq!(shown(&desk, "1 of 3"), 1, "{:?}", desk.words());
    desk.press("Show all", Modifiers::NONE);
    assert_eq!(shown(&desk, "3 of 3"), 1, "{:?}", desk.words());

    // A family whose tick is mixed shows every step on a press.
    desk.press("r = 2k", Modifiers::ALT);
    desk.press("OUT", Modifiers::NONE);
    assert_eq!(shown(&desk, "3 of 3"), 1, "{:?}", desk.words());

    // Hide all leaves the pane nothing to draw, and it waits in the data
    // browser.
    desk.press("Hide all", Modifiers::NONE);
    assert_eq!(
        desk.painted(|text| text == "Nothing plotted"),
        1,
        "{:?}",
        desk.words()
    );
}
