use super::*;

/// A held node's samples can differ in their last bit, and a fit to that span
/// fills the pane with rounding. A real ripple on the same level keeps its
/// span, and so does a small signal around zero.
#[test]
fn a_fit_reads_rounding_on_a_held_node_as_one_level() {
    let level = 0.999_995_000_024_839_f64;
    let next = f64::from_bits(level.to_bits() + 1);
    assert_eq!(
        pane_auto_y(Some((level, next)), None, &[]),
        Some((level / 1.1, next * 1.1))
    );
    for span in [(level, level + 1.0e-6), (-1.0e-15, 1.0e-15)] {
        assert_eq!(pane_auto_y(Some(span), None, &[]), Some(span));
    }
    assert_eq!(pane_auto_y(Some((0.0, 0.0)), None, &[]), Some((-1.0, 1.0)));
    assert_eq!(
        pane_auto_y(Some((-5.0, -5.0)), None, &[]),
        Some((-6.0, -4.0))
    );
}

/// An expression is fitted as a trace is: one that lies past the pane's
/// curves takes the same headroom, so every point of it is drawn inside the
/// plot. Fitted bare, a flat difference below the curves ran along the
/// plot's bottom edge and was not seen at all.
#[test]
fn an_expression_past_the_curves_is_drawn_inside_the_fit() {
    let model = volts(&["V(out)"]);
    let x = vec![0.0, 0.5e-3, 1.0e-3];
    let y = vec![-0.5, -0.5001, -0.5];
    let expression = ResolvedExpr {
        slot: 0,
        x: rspice_results::waveform::WaveformValues::from(x.clone()),
        y: rspice_results::waveform::WaveformValues::from(y.clone()),
        shape: Arc::new(rspice_ui_kit::plot::sample::SweepShape::of(&x)),
        color: egui::Color32::RED,
        cache_key: rspice_results::result_presentation::ResultPart::fixture(7),
        label: "V(a) - V(b)".to_owned(),
        y_extremes: Some((-0.5001, -0.5)),
        family_style: None,
        presentation_key: 0,
        reading: None,
    };
    let fit = PaneFit {
        traces: &[0],
        expressions: std::slice::from_ref(&expression),
        limits: &[],
        window: (0.0, 1.0e-3),
        log: false,
    };
    let (low, high) = pane_fit(&mut DerivedSeries::default(), &model, &fit, |_| {})
        .expect("the pane fits its curves");
    assert!(
        y.iter().all(|value| low < *value && *value < high),
        "{y:?} is drawn inside {low}..{high}"
    );
    assert!(
        (-0.5001 - low - (high - 1.0)).abs() < 1.0e-12,
        "the expression takes the headroom the curve takes: {low}..{high}"
    );
}

/// The tallest curve is stroked first and the flat ones over it, so a fast
/// signal leaves the slow ones beside it to be seen; the signal the reader
/// selected is stroked over them all.
#[test]
fn a_fast_signal_lies_under_the_slow_ones_and_the_selected_one_over_all() {
    use crate::waves::standing::in_order;
    let model = transient_of(&[
        ("V(fast)", "V", [0.0, 5.0]),
        ("V(flat)", "V", [2.49, 2.51]),
        ("V(ramp)", "V", [0.0, 1.0]),
    ]);
    let pane = model.unit_panes().into_iter().next().expect("a volts pane");
    let axis = rspice_ui_kit::plot::TraceAxis {
        min: 0.0,
        max: 5.0,
        scale: XScale::Linear,
    };
    let stroked = |selected: Option<&str>| {
        let mut session = ResultViewerState::default();
        session.selected_trace = selected
            .map(|name| SelectedResultTrace::from_identity(model.analysis_key, name.to_owned()));
        let standing = pane_standing(&mut session, &model, &pane.traces);
        let curves = pane.traces.iter().enumerate().map(|(at, &index)| {
            let trace = &model.traces[index];
            let rank = standing.rank((at, index, trace), axis, false);
            (rank, trace.name.as_str())
        });
        in_order(curves.collect())
    };
    assert_eq!(stroked(None), ["V(fast)", "V(ramp)", "V(flat)"]);
    assert_eq!(stroked(Some("V(ramp)")), ["V(fast)", "V(flat)", "V(ramp)"]);
    assert_eq!(stroked(Some("V(fast)")), ["V(ramp)", "V(flat)", "V(fast)"]);
}

/// A transient whose columns, all volts, are `names`, in that order.
fn volts(names: &[&str]) -> StripModel {
    let columns: Vec<(&str, &str)> = names.iter().map(|name| (*name, "V")).collect();
    transient(&columns)
}

/// A transient whose columns are `columns`, each its name and its unit, in
/// that order.
fn transient(columns: &[(&str, &str)]) -> StripModel {
    let ramps: Vec<_> = columns
        .iter()
        .map(|(name, unit)| (*name, *unit, [0.0, 1.0]))
        .collect();
    transient_of(&ramps)
}

/// A transient whose columns are `columns`, each its name, its unit and its
/// two values, in that order.
fn transient_of(columns: &[(&str, &str, [f64; 2])]) -> StripModel {
    let grid = vec![0.0, 1.0e-3];
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        rspice_results::analysis_result::AnalysisResult::new(
            1,
            rspice_results::analysis_type::AnalysisType::Transient,
            "Tran",
            0.0,
        )
        .with_waveforms(
            columns
                .iter()
                .map(|(name, unit, values)| {
                    rspice_results::waveform::RetainedTrace::new(
                        *name,
                        grid.clone(),
                        values.to_vec(),
                        "#fff",
                    )
                    .with_unit(*unit)
                })
                .collect(),
        ),
    );
    let mut models = crate::waves::build_models(
        &[&run],
        &mut crate::derived::DerivedSeries::default(),
        &rspice_ui_kit::tokens::Tokens::default(),
        crate::waves::ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &std::collections::HashSet::new(),
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    );
    models.remove(0)
}

/// What a control acting on a pane calls it: its curve, its two curves, or
/// its first curve and how many more it draws, each name counted once
/// however many curves draw it.
#[test]
fn a_pane_is_named_by_its_first_curve_and_how_many_more_it_draws() {
    let name = |names: &[&str]| {
        let model = volts(names);
        let pane = model.unit_panes().into_iter().next().expect("a volts pane");
        pane_name(&model, &pane)
    };
    assert_eq!(name(&["V(a)"]).as_deref(), Some("V(a)"));
    assert_eq!(name(&["V(a)", "V(b)"]).as_deref(), Some("V(a) and V(b)"));
    assert_eq!(
        name(&["V(a)", "V(b)", "V(a)", "V(c)"]).as_deref(),
        Some("V(a) +2")
    );
}

/// What a pane can be drawn against: each signal of its strip once, however
/// many curves draw it, the signals of the pane's own unit first, each in
/// the order the run holds them.
#[test]
fn a_pane_is_offered_each_signal_once_its_own_units_first() {
    let model = transient(&[
        ("V(a)", "V"),
        ("I(r1)", "A"),
        ("V(b)", "V"),
        ("V(a)", "V"),
        ("I(r2)", "A"),
    ]);
    let pane = model
        .unit_panes()
        .into_iter()
        .find(|pane| pane.quantity_unit() == "V")
        .expect("a volts pane");
    let menu = abscissa_menu(&ResultViewerState::default(), &model, &pane, None);
    assert_eq!(*menu.signals, ["V(a)", "V(b)", "I(r1)", "I(r2)"]);
    let amps = model
        .unit_panes()
        .into_iter()
        .find(|pane| pane.quantity_unit() == "A")
        .expect("an amps pane");
    let against_amps = abscissa_menu(&ResultViewerState::default(), &model, &amps, None);
    assert_eq!(*against_amps.signals, ["I(r1)", "I(r2)", "V(a)", "V(b)"]);
    // Every frame asks again: the strip's list is the one found before, not
    // a walk of its curves.
    let again = abscissa_menu(&ResultViewerState::default(), &model, &pane, None);
    assert!(std::sync::Arc::ptr_eq(&menu.signals, &again.signals));
}

/// A strip the reader sized down keeps room for its plot and two labels on
/// its axis, the others sharing what is left by their weights; with too
/// little for that, the strips share what there is evenly.
#[test]
fn a_strip_sized_down_keeps_room_for_its_plot() {
    assert_eq!(
        weighted_heights(300.0, &[Some(1.0), Some(0.05), None, Some(1.0)], 40.0),
        vec![130.0, 40.0, 0.0, 130.0]
    );
    assert_eq!(
        weighted_heights(300.0, &[Some(1.0), Some(2.0)], 40.0),
        vec![100.0, 200.0]
    );
    assert_eq!(
        weighted_heights(60.0, &[Some(1.0), Some(0.05)], 40.0),
        vec![30.0, 30.0]
    );
}
