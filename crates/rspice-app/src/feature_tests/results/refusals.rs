//! Refusals in Results said where the reader looks, through whole
//! application frames: an export format the result cannot be written in
//! greys Export with why, a style a strip no view keeps cannot take greys
//! its controls with why, a key refused at the pointer says why beside it,
//! and a failure met again on every frame raises one notice.

use std::collections::HashMap;

use egui::accesskit::{Node, NodeId, Role};
use egui::{Context, Event, Key, Modifiers, Pos2, RawInput, Rect, Vec2};

use crate::workbench::RSpiceApp;
use rspice_app_state::state::{
    AnalysisResult, AnalysisType, RetainedTrace, SimulationRun, SimulationRunLifecycle,
};
use rspice_app_state::workbench::workspace::Workspace;

const SIZE: Vec2 = egui::vec2(1600.0, 900.0);
const TIME: [f64; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];

/// A finished transient run whose V(out) peaks once, at 0.5, drawn on a
/// strip of volts, and the current I(R1) on a strip of amperes.
fn peaked_run() -> SimulationRun {
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new(
                "V(out)",
                TIME.to_vec(),
                vec![0.0, 0.4, 1.0, 0.4, 0.0],
                "#ffffff",
            )
            .with_unit("V"),
            RetainedTrace::new(
                "I(R1)",
                TIME.to_vec(),
                vec![0.0, 0.2, 0.5, 0.2, 0.0],
                "#ff8800",
            )
            .with_unit("A"),
        ]),
    );
    run
}

/// The whole application over the peaked run in Results, a frame at a time.
struct Desk {
    ctx: Context,
    app: RSpiceApp,
    time: f64,
}

impl Desk {
    fn new() -> Self {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.model.simulation.retained.runs = vec![peaked_run()].into();
        assert!(app.state.model.simulation.select_run(0));
        app.state.workbench.activate(Workspace::Results);
        let mut desk = Self {
            ctx,
            app,
            time: 0.0,
        };
        for _ in 0..3 {
            desk.frame(Vec::new());
        }
        desk
    }

    /// One whole application frame, as the shell paints it, with `events`.
    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.time += 0.05;
        let app = &mut self.app;
        self.ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
                events,
                time: Some(self.time),
                focused: true,
                ..Default::default()
            },
            |ui| {
                let ctx = ui.ctx().clone();
                app.prepare_frame(&ctx);
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(&ctx);
            },
        )
    }

    /// Press and release `key`, and return the frame after the release.
    fn press(&mut self, key: Key, at: Pos2) -> egui::FullOutput {
        let event = |pressed| Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![Event::PointerMoved(at), event(true)]);
        self.frame(vec![event(false)]);
        self.frame(Vec::new())
    }

    /// A place on the waveform plot over the strip of `unit`.
    fn over_the_strip(&mut self, unit: &str) -> Pos2 {
        for y in (120..860).step_by(40) {
            for x in (300..1400).step_by(100) {
                let at = egui::pos2(x as f32, y as f32);
                self.frame(vec![Event::PointerMoved(at)]);
                self.frame(Vec::new());
                if self
                    .app
                    .state
                    .results
                    .results
                    .session
                    .plot_pointer
                    .as_ref()
                    .is_some_and(|pointer| pointer.unit == unit)
                {
                    return at;
                }
            }
        }
        panic!("no place of the window stands over the strip of {unit}");
    }

    /// The failure notices raised so far, by title.
    fn failures(&self) -> Vec<String> {
        self.app
            .state
            .workbench
            .toasts
            .queued()
            .iter()
            .map(|toast| toast.title().to_owned())
            .collect()
    }
}

/// Every text a frame painted.
fn painted(output: &egui::FullOutput) -> Vec<String> {
    fn texts(shape: &egui::Shape, into: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => into.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, into)),
            _ => {}
        }
    }
    let mut painted = Vec::new();
    for clipped in &output.shapes {
        texts(&clipped.shape, &mut painted);
    }
    painted
}

fn nodes(output: &egui::FullOutput) -> HashMap<NodeId, Node> {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|update| update.nodes.iter().cloned().collect())
        .unwrap_or_default()
}

/// Touchstone holds a network, and a transient is none: the form greys
/// Export and says so before a save dialog could open.
#[test]
fn an_export_format_the_result_cannot_be_written_in_greys_export_with_why() {
    let mut desk = Desk::new();
    crate::workbench::menu_bar::open_dataset_export_picker(&mut desk.app.state);
    desk.app
        .state
        .results
        .dataset_export
        .as_mut()
        .expect("the form opens over the transient")
        .format = 1;
    let mut output = desk.frame(Vec::new());
    for _ in 0..3 {
        output = desk.frame(Vec::new());
    }
    let nodes = nodes(&output);
    // The form's own Export button, not the one on the Waves bar.
    let form = nodes
        .values()
        .find(|node| node.role() == Role::Dialog && node.label() == Some("Export result dataset"))
        .and_then(Node::bounds)
        .expect("the export form");
    let export = nodes
        .values()
        .find(|node| {
            node.role() == Role::Button
                && node.label() == Some("Export\u{2026}")
                && node.bounds().is_some_and(|button| {
                    form.x0 <= button.x0
                        && button.x1 <= form.x1
                        && form.y0 <= button.y0
                        && button.y1 <= form.y1
                })
        })
        .expect("the form's Export button");
    assert!(export.is_disabled(), "Export takes no press");
    let words = painted(&output);
    assert!(
        words
            .iter()
            .any(|text| text.contains("The active result holds no S-parameter matrix")),
        "{words:?}"
    );
    assert!(
        desk.app.state.results.dataset_export.is_some(),
        "the form stays open for another format"
    );
}

/// A trace on a strip no view keeps cannot be given a style: the
/// inspector's style rows grey, and hovering one says why.
#[test]
fn a_style_for_a_strip_no_view_keeps_is_greyed_with_why() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.simulation.retained.runs = vec![peaked_run()].into();
    assert!(app.state.model.simulation.select_run(0));
    app.state.workbench.activate(Workspace::Results);
    let run = &app.state.model.simulation.retained.runs[0];
    app.state.results.results.session.selected_trace = Some(
        rspice_results_ui::selection::SelectedResultTrace::from_run_indices(run, 0, 0)
            .expect("V(out) is selectable"),
    );
    // No view keeps the strip: the shown run has no working view, and no
    // saved document's pane draws it.
    let session = &mut app.state.results.results.session;
    session.working_view_panes.clear();
    session.persistent_pane_context = None;

    let ctx = Context::default();
    ctx.set_os(egui::os::OperatingSystem::Nix);
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut time = 0.0;
    let mut pass = |app: &mut RSpiceApp, events: Vec<Event>| {
        time += 0.25;
        ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(super::inspector::INSPECTOR_DEFAULT_WIDTH, 2400.0),
                )),
                events,
                time: Some(time),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        rspice_app_workbench::workbench::docks::inspector::show(
                            ui,
                            app,
                            crate::feature_tests::dock_header_height(),
                        )
                    });
            },
        )
    };
    let mut output = pass(&mut app, Vec::new());
    for _ in 0..2 {
        output = pass(&mut app, Vec::new());
    }
    let nodes = nodes(&output);
    let width = nodes
        .values()
        .find(|node| node.label() == Some("Width"))
        .expect("the Width row");
    let bounds = width.bounds().expect("the Width row is laid out");
    let row = egui::pos2(
        (super::inspector::INSPECTOR_DEFAULT_WIDTH * 0.75).min(bounds.x1 as f32 + 120.0),
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );
    let disabled = nodes
        .values()
        .filter(|node| {
            node.is_disabled()
                && node
                    .bounds()
                    .is_some_and(|rect| rect.y0 <= f64::from(row.y) && f64::from(row.y) <= rect.y1)
        })
        .count();
    assert!(disabled > 0, "the Width row is greyed");
    // The pointer comes to rest on the row, and the hover waits its delay.
    let mut words = painted(&pass(&mut app, vec![Event::PointerMoved(row)]));
    for _ in 0..6 {
        words = painted(&pass(&mut app, Vec::new()));
    }
    assert!(
        words
            .iter()
            .any(|text| text == "No view keeps this strip, so 'V(out)' keeps its style."),
        "{words:?}"
    );
}

/// A key at the pointer that cannot do what it asks says why beside the
/// pointer: M over a strip no view keeps places no marker.
#[test]
fn a_refused_key_at_the_pointer_says_why_beside_it() {
    let mut desk = Desk::new();
    let at = desk.over_the_strip("V");
    // No view keeps the strip the pointer stands on.
    let session = &mut desk.app.state.results.results.session;
    session.working_view_panes.clear();
    session.persistent_pane_context = None;
    let output = desk.press(Key::M, at);
    let sentence = "No view keeps this strip, so the marker on 'V(out)' was not placed.";
    assert!(
        painted(&output).iter().any(|text| text == sentence),
        "the note beside the pointer says why: {:?}",
        painted(&output)
    );
    assert_eq!(desk.app.state.prompt_text(), Some(sentence));
    assert!(
        desk.app
            .state
            .results
            .results
            .session
            .document_markers
            .is_empty(),
        "no marker is placed"
    );
    assert!(desk.failures().is_empty(), "a refusal is not a failure");
}

/// A change the view refuses again on every frame, a strip of more units
/// than a strip holds, raises one failure notice while it lasts, not one a
/// frame.
#[test]
fn a_failure_met_on_every_frame_raises_one_notice() {
    use rspice_results::visualization_document::{SignalForm, Strip, StripAxis, StripMember};
    let mut desk = Desk::new();
    let analysis = desk.app.state.results.results.session.working_view_panes[0].analysis;
    let crowded = Strip {
        key: "crowded".to_owned(),
        weight: None,
        locked: false,
        axes: ["V", "A", "W", "Hz", "s"]
            .iter()
            .map(|unit| StripAxis {
                unit: (*unit).to_owned(),
                members: vec![StripMember::Signal {
                    name: format!("X({unit})"),
                    form: SignalForm::Value,
                }],
            })
            .collect(),
    };
    for _ in 0..6 {
        desk.app
            .state
            .results
            .results
            .session
            .strip_layouts
            .insert(analysis, vec![crowded.clone()]);
        desk.frame(Vec::new());
    }
    assert_eq!(desk.failures(), ["View change not kept"]);
}
