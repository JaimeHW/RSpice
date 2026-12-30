//! Signals of other runs, ticked over the run shown.

use rspice_results::result_presentation::SourceWaveformPresentationKey;
use rspice_results_ui::selection::ResultBrowserSelectionKey;
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::state::{AnalysisResult, AnalysisType, RetainedTrace};
use crate::workbench::commands::result_navigation::ticked_result_quantities;
use crate::workbench::documents::result_document::browser_plot::{
    last_strip_models, overlay_refusal, plotted_signal_color,
};
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultsTestHost, set_result_quantity_ticked, waves,
};

/// A run of a transient that holds `names`, shown as the newest.
fn run_of(host: &mut ResultsTestHost, kind: AnalysisType, names: &[&str]) {
    let waveforms = names
        .iter()
        .map(|name| RetainedTrace::new(*name, vec![0.0, 1.0], vec![0.0, 1.0], "#fff"))
        .collect();
    let run = host.model.simulation.start_run();
    run.add_analysis(AnalysisResult::new(1, kind, "TRAN").with_waveforms(waveforms));
}

/// The signal `name` of the run `back` runs before the newest.
fn signal(host: &ResultsTestHost, back: usize, name: &str) -> SourceWaveformPresentationKey {
    let run = &host.model.simulation.retained.runs[back];
    let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    SourceWaveformPresentationKey::new(analysis, name)
}

fn tick(host: &mut ResultsTestHost, key: &SourceWaveformPresentationKey, ticked: bool) {
    let key = ResultBrowserSelectionKey::Waveform(key.clone());
    set_result_quantity_ticked(&mut host.results_parts(), &key, ticked);
}

fn ticked(host: &ResultsTestHost, key: &SourceWaveformPresentationKey) -> bool {
    ticked_result_quantities(&host.model, &host.results.results)
        .contains(&ResultBrowserSelectionKey::Waveform(key.clone()))
}

/// Draw the plot, and tell each curve of another run on it: its run, its
/// signal and its colour.
fn others_drawn(host: &mut ResultsTestHost) -> Vec<(u64, String, egui::Color32)> {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| waves::show(ui, &mut host.results_parts()));
    });
    let parts = host.results_parts();
    let models = last_strip_models(&parts).expect("the plot is drawn");
    let traces = models.iter().flat_map(|model| &model.traces);
    let others = traces.filter(|trace| trace.overlay);
    others
        .map(|trace| {
            let name = trace.source_waveform_name.to_string();
            (trace.run_id, name, trace.color)
        })
        .collect()
}

fn names(drawn: &[(u64, String, egui::Color32)]) -> Vec<&str> {
    drawn.iter().map(|(_, name, _)| name.as_str()).collect()
}

/// The colour the plot drew the signal `key`, its run's column `column`, in.
fn color(
    host: &mut ResultsTestHost,
    key: &SourceWaveformPresentationKey,
    column: usize,
) -> egui::Color32 {
    let parts = host.results_parts();
    plotted_signal_color(
        last_strip_models(&parts),
        &[egui::Color32::PLACEHOLDER],
        key.analysis(),
        column,
        "",
    )
}

/// One signal of another run goes on the plot by itself, in the colour the
/// shown run draws it in, and one the shown run does not have in a colour of
/// its own; each comes off by itself.
#[test]
fn a_signal_of_another_run_is_plotted_by_itself() {
    let mut host = ResultsTestHost::default();
    run_of(
        &mut host,
        AnalysisType::Transient,
        &["V(in)", "V(out)", "V(only)"],
    );
    run_of(&mut host, AnalysisType::Transient, &["V(in)", "V(out)"]);
    let (out, only) = (signal(&host, 1, "V(out)"), signal(&host, 1, "V(only)"));

    tick(&mut host, &out, true);
    let drawn = others_drawn(&mut host);
    assert_eq!(names(&drawn), ["V(out)"]);
    let shown = signal(&host, 0, "V(out)");
    assert_eq!(drawn[0].2, color(&mut host, &shown, 1));
    assert!(ticked(&host, &out) && !ticked(&host, &signal(&host, 1, "V(in)")));

    tick(&mut host, &only, true);
    let drawn = others_drawn(&mut host);
    assert_eq!(names(&drawn), ["V(out)", "V(only)"]);
    let own = drawn[1].2;
    assert_eq!(own, color(&mut host, &only, 2), "its row has its colour");
    for (name, column) in [("V(in)", 0), ("V(out)", 1)] {
        let shown = signal(&host, 0, name);
        assert_ne!(own, color(&mut host, &shown, column));
    }

    tick(&mut host, &out, false);
    assert_eq!(names(&others_drawn(&mut host)), ["V(only)"]);
    assert!(ticked(&host, &shown), "the shown run's own curve stays");
}

/// A signal of another run moves to a strip of its own. One the shown run
/// draws too has its place, and is said to move with it.
#[test]
fn a_signal_of_another_run_moves_to_a_strip_of_its_own() {
    use rspice_results_ui::waves::strip_layout::{Curve, kept_together, move_to_new_strip};

    let mut host = ResultsTestHost::default();
    run_of(&mut host, AnalysisType::Transient, &["V(out)", "V(only)"]);
    run_of(&mut host, AnalysisType::Transient, &["V(out)"]);
    for name in ["V(out)", "V(only)"] {
        let key = signal(&host, 1, name);
        tick(&mut host, &key, true);
    }
    assert_eq!(names(&others_drawn(&mut host)), ["V(out)", "V(only)"]);
    let (analysis, strips) = {
        let parts = host.results_parts();
        let model = &last_strip_models(&parts).expect("the plot is drawn")[0];
        let other = |name: &str| {
            let named = |trace: &rspice_results_ui::waves::StripTrace| {
                trace.overlay && trace.source_waveform_name == name
            };
            model.traces.iter().position(named).expect("a drawn curve")
        };
        let (out, only) = (other("V(out)"), other("V(only)"));
        assert!(kept_together(model, &model.traces[out]).is_some());
        assert_eq!(kept_together(model, &model.traces[only]), None);
        let strips = move_to_new_strip(model, Curve::Trace(only)).expect("it moves");
        (model.analysis_key, strips)
    };
    host.results
        .results
        .session
        .strip_layouts
        .insert(analysis, strips);

    others_drawn(&mut host);
    let parts = host.results_parts();
    let model = &last_strip_models(&parts).expect("the plot is drawn")[0];
    let on_each: Vec<Vec<&str>> = model
        .unit_panes()
        .iter()
        .map(|pane| {
            pane.all_traces()
                .map(|index| model.traces[index].source_waveform_name.as_str())
                .collect()
        })
        .collect();
    assert_eq!(on_each, [vec!["V(out)", "V(out)"], vec!["V(only)"]]);
}

/// A signal taken off a run overlaid whole leaves the run's other curves.
#[test]
fn a_signal_taken_off_an_overlaid_run_leaves_the_others() {
    let mut host = ResultsTestHost::default();
    for _ in 0..2 {
        run_of(
            &mut host,
            AnalysisType::Transient,
            &["V(a)", "V(b)", "V(c)"],
        );
    }
    let earlier = signal(&host, 1, "V(b)");
    let dataset = earlier.analysis().dataset_id();
    assert!(host.model.simulation.toggle_dataset_overlay(dataset));
    assert_eq!(names(&others_drawn(&mut host)), ["V(a)", "V(b)", "V(c)"]);

    tick(&mut host, &earlier, false);
    assert_eq!(names(&others_drawn(&mut host)), ["V(a)", "V(c)"]);
    assert!(!host.model.simulation.is_dataset_overlaid(dataset));
    assert!(ticked(&host, &signal(&host, 0, "V(b)")));
}

/// A signal is refused only when the run shown has no plot of its kind.
#[test]
fn a_signal_of_another_run_is_refused_only_without_a_plot_of_its_kind() {
    let mut host = ResultsTestHost::default();
    run_of(&mut host, AnalysisType::Ac, &["V(gain)"]);
    run_of(&mut host, AnalysisType::Transient, &["V(only)"]);
    run_of(&mut host, AnalysisType::Transient, &["V(out)"]);
    let (sweep, only) = (signal(&host, 2, "V(gain)"), signal(&host, 1, "V(only)"));
    let parts = host.results_parts();
    assert_eq!(overlay_refusal(&parts, &only), None);
    assert!(overlay_refusal(&parts, &sweep).is_some());

    tick(&mut host, &sweep, true);
    assert!(!ticked(&host, &sweep));
    assert_eq!(names(&others_drawn(&mut host)), Vec::<&str>::new());
}
