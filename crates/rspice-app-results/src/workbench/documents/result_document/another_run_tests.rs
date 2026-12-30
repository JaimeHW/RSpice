//! A sheet draws the run, the analysis and the value it names. What one frame
//! keeps of a curve for the next may never stand in for another run's, though
//! both hold as many samples in columns of the same names.

use super::*;
use rspice_app_runs::simulation::controller::test_execution::{
    plot_every_signal, run_manual_batch,
};
use rspice_ui_kit::raster::HeadlessContext as _;

/// Every point of the lines and dots a shape paints, to a hundredth of a
/// point.
fn points(shape: &egui::Shape, into: &mut Vec<(i64, i64)>) {
    let mut push = |at: egui::Pos2| {
        into.push((
            (f64::from(at.x) * 100.0).round() as i64,
            (f64::from(at.y) * 100.0).round() as i64,
        ));
    };
    match shape {
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| points(shape, into)),
        egui::Shape::Path(path) => path.points.iter().copied().for_each(push),
        egui::Shape::LineSegment { points, .. } => points.iter().copied().for_each(push),
        egui::Shape::Circle(circle) => push(circle.center),
        egui::Shape::Mesh(mesh) => mesh.vertices.iter().for_each(|vertex| push(vertex.pos)),
        _ => {}
    }
}

/// What `viewer` paints of the run shown, after frames enough to settle: its
/// panel first, then its page, as the window draws them.
fn painted(
    ctx: &egui::Context,
    state: &mut ResultsTestHost,
    viewer: ResultViewer,
) -> Vec<(i64, i64)> {
    let mut controller = SimulationController::new();
    let mut drawn = Vec::new();
    for _ in 0..3 {
        state.quick_frame();
        state.results.results.session.viewer = viewer;
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::Panel::right("inspector")
                    .show(ctx, |ui| right_panel(ui, &mut state.results_parts()));
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_viewer_well(ui, &mut state.results_parts(), &mut controller);
                });
            },
        );
        drawn.clear();
        for clipped in &output.shapes {
            points(&clipped.shape, &mut drawn);
        }
    }
    drawn
}

fn window() -> egui::Context {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx
}

/// Show run `index`, on the first of its analyses `viewer` draws.
fn pick(state: &mut ResultsTestHost, viewer: ResultViewer, index: usize) {
    assert!(state.model.simulation.select_run(index));
    let analyses = state.model.simulation.retained.runs[index].analyses.len();
    assert!(
        (0..analyses).any(|analysis| {
            state.model.simulation.select_analysis(analysis)
                && viewer_availability(state.results_reads(), viewer).available
        }),
        "run {index} has nothing for {viewer:?}"
    );
}

/// Draw the second of two runs of one shape, then pick the first: the sheet
/// paints what it paints when only the first was ever shown.
fn assert_the_run_picked_is_drawn(viewer: ResultViewer, runs: [crate::state::SimulationRun; 2]) {
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = runs.to_vec().into();
    let alone = |index: usize| {
        let mut fresh = ResultsTestHost::default();
        fresh.model.simulation.retained.runs = runs.to_vec().into();
        pick(&mut fresh, viewer, index);
        painted(&window(), &mut fresh, viewer)
    };
    let (first, second) = (alone(0), alone(1));
    assert_ne!(first, second, "the two runs draw different curves");

    let ctx = window();
    pick(&mut state, viewer, 1);
    assert_eq!(painted(&ctx, &mut state, viewer), second);
    pick(&mut state, viewer, 0);
    assert_eq!(painted(&ctx, &mut state, viewer), first, "{viewer:?}");
}

/// Two runs of the deck `deck` writes for a value, numbered as they ran.
fn two_runs(deck: impl Fn(&str) -> String) -> [crate::state::SimulationRun; 2] {
    [(1, "1k"), (2, "3k")].map(|(id, value)| {
        let mut run = plot_every_signal(run_manual_batch(&deck(value)));
        run.id = id;
        run
    })
}

#[test]
fn the_smith_chart_draws_the_run_picked() {
    assert_the_run_picked_is_drawn(
        ResultViewer::Smith,
        two_runs(|r| {
            format!(
                "* a load on one port\nR1 out 0 {r}\nC1 out 0 10p\n\
                 .sp dec 5 1meg 1gig PORT1=(out)\n.end\n"
            )
        }),
    );
}

#[test]
fn the_harmonic_spectrum_draws_the_run_picked() {
    assert_the_run_picked_is_drawn(
        ResultViewer::HarmonicBalance,
        two_runs(|r| {
            format!(
                "* a clipped divider\nV1 in 0 SIN(0 2 1meg)\nR1 in out 1k\nR2 out 0 {r}\n\
                 D1 out 0 dio\n.model dio D(is=1e-14)\n.hb 1meg\n.end\n"
            )
        }),
    );
}

#[test]
fn the_nyquist_locus_draws_the_run_picked() {
    assert_the_run_picked_is_drawn(
        ResultViewer::Nyquist,
        two_runs(|r| {
            format!(
                "* a loop of one pole\nE1 out 0 sense 0 -100\nVprobe out drive 0\n\
                 R1 drive sense {r}\nC1 sense 0 159.154943091895n\n\
                 .stb lin 9 10 1k probe=Vprobe\n.end\n"
            )
        }),
    );
}

#[test]
fn the_phase_noise_sheet_draws_the_run_picked() {
    use crate::state::{
        AnalysisResult, AnalysisResultFamilyMetadata, AnalysisType, RetainedTrace, SimulationRun,
    };
    let run = |id: u64, knee: i32| {
        let offsets: Vec<f64> = (3..8).map(|decade| 10f64.powi(decade)).collect();
        // Down 30 dB a decade to the knee and 20 dB a decade past it.
        let levels: Vec<f64> = (0..5)
            .map(|k| -60.0 - 20.0 * f64::from(k) - 10.0 * f64::from(k.min(knee)))
            .collect();
        let mut run = SimulationRun::new(id);
        run.lifecycle = crate::state::SimulationRunLifecycle::Completed;
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Pnoise, "PNOISE")
                .with_waveforms(vec![RetainedTrace::new(
                    "phase_noise",
                    offsets,
                    levels,
                    "#ffffff",
                )])
                .with_family_metadata(AnalysisResultFamilyMetadata::PeriodicNoise {
                    output_quantity: crate::state::PeriodicNoiseOutputQuantity::PhaseNoiseDbcPerHz,
                    carrier_frequency_hz: Some(1.0e9),
                }),
        );
        run
    };
    assert_the_run_picked_is_drawn(ResultViewer::PhaseNoise, [run(1, 1), run(2, 3)]);
}

/// One run is enough on the Sweep sheet: another output is another curve.
#[test]
fn the_sweep_sheet_draws_the_output_picked() {
    let run = run_manual_batch(
        "* stepped divider\n.param r=1k\nV1 in 0 DC 1\nR1 in out {r}\nR2 out 0 1k\n\
         .tran 1u 10u\n.step param r list 1k 2k 4k\n.meas tran low find V(out) at=5u\n\
         .meas tran high param='1-low'\n.end\n",
    );
    let host = || {
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run.clone()].into();
        assert!(state.model.simulation.select_run(0));
        state
    };
    let pick = |state: &mut ResultsTestHost, output: &str| {
        state.results.results.session.sweep.output = Some(output.to_owned());
    };
    let alone = |output: &str| {
        let mut fresh = host();
        pick(&mut fresh, output);
        painted(&window(), &mut fresh, ResultViewer::Sweep)
    };
    let (low, high) = (alone("low"), alone("high"));
    assert_ne!(low, high, "the two outputs draw different curves");

    let (ctx, mut state) = (window(), host());
    pick(&mut state, "low");
    assert_eq!(painted(&ctx, &mut state, ResultViewer::Sweep), low);
    pick(&mut state, "high");
    assert_eq!(painted(&ctx, &mut state, ResultViewer::Sweep), high);
}
