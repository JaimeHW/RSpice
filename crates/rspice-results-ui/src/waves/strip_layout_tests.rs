//! What the strip menus and drags make of a transient's waveform stack.
use super::*;
use crate::derived::DerivedSeries;
use crate::waves::ProjectionOptions;
use rspice_results::{
    analysis_result::AnalysisResult, analysis_type::AnalysisType, waveform::RetainedTrace,
};
use rspice_ui_kit::raster::HeadlessContext as _;
use rspice_ui_kit::tokens::Tokens;
use std::collections::HashSet;

/// A transient over 1 ms whose columns are `columns`, each a name, a unit
/// and the values it holds over three samples.
/// Show or hide the trace at `index`, as the model cache does when the
/// reader plots or removes its curve.
fn show(model: &mut StripModel, index: usize, visible: bool) {
    model.traces[index].visible = visible;
    model.forget_trace_panes();
}

fn model(columns: &[(&str, &str, [f64; 3])]) -> StripModel {
    let grid = vec![0.0, 0.5e-3, 1.0e-3];
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(
            columns
                .iter()
                .map(|(name, unit, values)| {
                    RetainedTrace::new(*name, grid.clone(), values.to_vec(), "#fff")
                        .with_unit(*unit)
                })
                .collect(),
        ),
    );
    let mut models = crate::waves::build_models(
        &[&run],
        &mut DerivedSeries::default(),
        &Tokens::default(),
        ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &HashSet::new(),
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    );
    crate::waves::extent::resolve_x_ranges(&mut models, &mut DerivedSeries::default());
    models.remove(0)
}

/// A 5 V rail and the 2 mV ripple on it, both volts.
fn rail_and_ripple() -> StripModel {
    model(&[
        ("V(rail)", "V", [5.0, 5.0, 5.0]),
        ("V(ripple)", "V", [0.0, 2.0e-3, -2.0e-3]),
    ])
}

fn trace(model: &StripModel, name: &str) -> Curve {
    Curve::Trace(
        model
            .traces
            .iter()
            .position(|trace| trace.name == name)
            .expect("the trace"),
    )
}

/// The trace names each strip draws, axis by axis.
fn drawn(model: &StripModel) -> Vec<Vec<Vec<String>>> {
    let name = |index: &usize| model.traces[*index].name.clone();
    model
        .unit_panes()
        .iter()
        .map(|pane| {
            std::iter::once(pane.traces.iter().map(name).collect())
                .chain(
                    pane.secondary
                        .iter()
                        .map(|axis| axis.traces.iter().map(name).collect()),
                )
                .collect()
        })
        .collect()
}

#[test]
fn one_drag_takes_a_ripple_off_its_rail_onto_a_strip_of_its_own() {
    let mut model = rail_and_ripple();
    assert_eq!(drawn(&model), [[["V(rail)", "V(ripple)"]]]);

    let ripple = trace(&model, "V(ripple)");
    model.arrangement = move_to_gap(&model, ripple, 1).expect("a gap takes the ripple");

    assert_eq!(drawn(&model), [[["V(rail)"]], [["V(ripple)"]]]);
    let panes = model.unit_panes();
    assert_ne!(
        panes[0].slot, panes[1].slot,
        "the two strips keep their zoom apart"
    );
}

#[test]
fn a_ripple_given_an_axis_of_its_own_stays_on_its_rails_strip() {
    let mut model = rail_and_ripple();
    let ripple = trace(&model, "V(ripple)");
    model.arrangement = move_to_new_axis(&model, ripple).expect("a second volts axis");

    assert_eq!(drawn(&model), [[vec!["V(rail)"], vec!["V(ripple)"]]]);
    let panes = model.unit_panes();
    assert_eq!(panes[0].secondary[0].unit, "V");
    assert_ne!(
        panes[0].slot, panes[0].secondary[0].slot,
        "each volts axis keeps its own range"
    );
    let back = move_to_axis(&model, ripple, 0).expect("back onto the rail's axis");
    model.arrangement = back;
    assert_eq!(drawn(&model), [[["V(rail)", "V(ripple)"]]]);
}

#[test]
fn a_current_dropped_on_a_voltage_strip_reads_against_an_axis_of_its_own() {
    let mut model = model(&[
        ("V(out)", "V", [0.0, 1.0, 2.0]),
        ("I(load)", "A", [0.0, 1.0e-3, 2.0e-3]),
    ]);
    assert_eq!(drawn(&model), [[["V(out)"]], [["I(load)"]]]);
    let current = trace(&model, "I(load)");

    model.arrangement = move_to_strip(&model, current, 0).expect("the volts strip takes amps");

    assert_eq!(drawn(&model), [[vec!["V(out)"], vec!["I(load)"]]]);
    let panes = model.unit_panes();
    assert_eq!(panes[0].axis, "V");
    assert_eq!(panes[0].secondary[0].unit, "A");
    assert_ne!(panes[0].slot, panes[0].secondary[0].slot);
}

/// Five columns of five units.
const FIVE_UNITS: [(&str, &str, [f64; 3]); 5] = [
    ("V(a)", "V", [0.0; 3]),
    ("I(b)", "A", [0.0; 3]),
    ("P(c)", "W", [0.0; 3]),
    ("R(d)", "\u{3a9}", [0.0; 3]),
    ("T(e)", "K", [0.0; 3]),
];

#[test]
fn a_strip_refuses_a_fifth_unit_and_says_why() {
    let stack = model(&FIVE_UNITS);
    assert_eq!(stack.unit_panes().len(), 5);

    let reason = combine_all_strips(&stack).expect_err("five units on one strip");
    assert!(reason.contains("four Y axes"), "{reason}");
    assert!(reason.contains("K curve"), "{reason}");

    let mut four = model(&FIVE_UNITS);
    four.arrangement = combine_first_four(&stack);
    assert_eq!(four.unit_panes().len(), 2);
    let fifth = trace(&four, "T(e)");
    let reason = move_to_strip(&four, fifth, 0).expect_err("a fifth axis");
    assert!(reason.contains("four Y axes"), "{reason}");
}

/// The first four strips merged into one, the fifth left alone.
fn combine_first_four(model: &StripModel) -> Vec<Strip> {
    let mut strips = layout(model);
    let rest = strips.split_off(1);
    for strip in rest.iter().take(3) {
        for axis in &strip.axes {
            strips[0].axes.push(axis.clone());
        }
    }
    strips.extend(rest.into_iter().skip(3));
    strips
}

#[test]
fn a_pinned_range_stays_with_its_strip_when_a_strip_above_it_goes() {
    let mut model = model(&[
        ("V(a)", "V", [0.0; 3]),
        ("V(b)", "V", [0.0; 3]),
        ("V(c)", "V", [0.0; 3]),
    ]);
    model.arrangement = split_all_strips(&model).expect("three strips");
    let slot_of_c = model.unit_panes()[2].slot;

    let b = model
        .traces
        .iter()
        .position(|trace| trace.name == "V(b)")
        .expect("V(b)");
    show(&mut model, b, false);

    let panes = model.unit_panes();
    assert_eq!(panes.len(), 2, "a strip with nothing to draw takes no room");
    assert_eq!(
        panes[1].slot, slot_of_c,
        "the third strip's range is kept by what it is, not where it stands"
    );
}

#[test]
fn split_and_merge_undo_each_other() {
    let mut model = rail_and_ripple();
    model.arrangement = split_strip(&model, 0).expect("two curves split");
    assert_eq!(drawn(&model), [[["V(rail)"]], [["V(ripple)"]]]);
    assert!(split_strip(&model, 0).is_err(), "one curve does not split");

    model.arrangement = merge_with_strip_above(&model, 1).expect("the ripple joins the rail");
    assert_eq!(drawn(&model), [[["V(rail)", "V(ripple)"]]]);
    assert!(merge_with_strip_above(&model, 0).is_err());

    model.arrangement = strip_by_unit(&model).expect("back to a strip per unit");
    assert!(model.arrangement.is_empty());
    assert!(strip_by_unit(&model).is_err());
}

#[test]
fn a_copy_draws_the_curve_on_both_strips() {
    let mut model = rail_and_ripple();
    let ripple = trace(&model, "V(ripple)");
    model.arrangement = copy_to_new_strip(&model, ripple).expect("a copy");
    assert_eq!(
        drawn(&model),
        [vec![vec!["V(rail)", "V(ripple)"]], vec![vec!["V(ripple)"]]]
    );
}

/// A removed curve leaves every strip that listed it, its copy's too, and
/// plotted again it goes back to its unit's strip.
#[test]
fn a_removed_curve_leaves_every_strip_and_comes_back_to_its_units() {
    let mut model = rail_and_ripple();
    let ripple = trace(&model, "V(ripple)");
    model.arrangement = copy_to_new_strip(&model, ripple).expect("a copy");
    model.arrangement = move_to_new_axis(&model, ripple).expect("an axis of its own");
    model.arrangement = remove(&model, ripple).expect("removed");
    let Curve::Trace(index) = ripple else {
        unreachable!()
    };
    show(&mut model, index, false);
    assert_eq!(drawn(&model), [[["V(rail)"]]]);
    show(&mut model, index, true);
    assert_eq!(drawn(&model), [[["V(rail)", "V(ripple)"]]]);
}

#[test]
fn a_hidden_curve_comes_back_to_the_strip_that_listed_it() {
    let mut model = model(&[
        ("V(a)", "V", [0.0; 3]),
        ("V(b)", "V", [0.0; 3]),
        ("V(c)", "V", [0.0; 3]),
    ]);
    let c = trace(&model, "V(c)");
    model.arrangement = move_to_new_strip(&model, c).expect("V(c) apart");
    let Curve::Trace(index) = c else {
        unreachable!()
    };
    show(&mut model, index, false);
    // Another edit while V(c) is hidden writes the strips down again.
    let a = trace(&model, "V(a)");
    model.arrangement = move_to_new_strip(&model, a).expect("V(a) apart");
    show(&mut model, index, true);
    assert_eq!(drawn(&model), [[["V(b)"]], [["V(a)"]], [["V(c)"]]]);
}

#[test]
fn a_locked_strip_keeps_its_height() {
    let mut model = rail_and_ripple();
    model.arrangement = split_strip(&model, 0).expect("two strips");
    model.arrangement = resize(&model, 0, (3.0, 1.0)).expect("a divider drag");
    let weights: Vec<f32> = model.unit_panes().iter().map(|pane| pane.weight).collect();
    assert!(
        (weights[0] - 1.5).abs() < 1e-6 && (weights[1] - 0.5).abs() < 1e-6,
        "{weights:?}"
    );

    model.arrangement = set_locked(&model, 0, true).expect("lock");
    assert!(resize(&model, 0, (1.0, 1.0)).is_err());
    model.arrangement = equalise(&model).expect("the unlocked strip evens out");
    let weights: Vec<f32> = model.unit_panes().iter().map(|pane| pane.weight).collect();
    assert!(
        (weights[0] - 1.5).abs() < 1e-6 && (weights[1] - 1.0).abs() < 1e-6,
        "{weights:?}"
    );
}

#[test]
fn a_header_drag_reorders_the_strips() {
    let mut model = model(&[("V(a)", "V", [0.0; 3]), ("I(b)", "A", [0.0; 3])]);
    model.arrangement = reorder(&model, 1, 0).expect("amps above volts");
    assert_eq!(drawn(&model), [[["I(b)"]], [["V(a)"]]]);
}

/// Run `frames` passes of `pass` over a 900 x 600 surface with the pointer
/// at `pointer` and `events` in the first pass, and give back the last
/// pass' output.
fn frames(
    ctx: &egui::Context,
    pointer: egui::Pos2,
    events: Vec<egui::Event>,
    count: usize,
    mut pass: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut output = None;
    for frame in 0..count {
        let mut frame_events = vec![egui::Event::PointerMoved(pointer)];
        if frame == 0 {
            frame_events.extend(events.iter().cloned());
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            events: frame_events,
            ..Default::default()
        };
        output = Some(ctx.run_headless(input, &mut pass));
    }
    output.expect("at least one pass")
}

/// Every text a pass painted.
fn painted_text(output: &egui::FullOutput) -> Vec<String> {
    fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut out);
    }
    out
}

#[test]
fn every_curve_a_strip_draws_reads_out_on_hover() {
    let names: Vec<String> = (1..=12).map(|node| format!("V(n{node})")).collect();
    let columns: Vec<(&str, &str, [f64; 3])> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let level = index as f64;
            (name.as_str(), "V", [level, level + 0.5, level])
        })
        .collect();
    let model = model(&columns);
    let pane = model.unit_panes().remove(0);
    assert_eq!(pane.traces.len(), 12);
    let (x0, x1) = model.x_range.expect("the strip has an X range");
    let ctx = egui::Context::default();
    let mut cache = rspice_ui_kit::plot::DecimationCache::default();
    let output = frames(&ctx, egui::pos2(450.0, 300.0), Vec::new(), 3, |ui| {
        super::super::pane::show_plot(
            ui,
            &mut cache,
            &model,
            &pane,
            super::super::pane::PanePlot {
                x_range: (x0, x1),
                x_bounds: None,
                auto_y: (0.0, 12.0),
                expression_rows: &[],
                y_view: None,
                log_y: false,
                left_margin: 64.0,
                readout: Default::default(),
                quantity: Default::default(),
                minor_grid: false,
                trace_width: 1.8,
                horizontal_cursors: [None, None],
                horizontal_cursor_interactive: false,
                cursor_tabs: rspice_ui_kit::plot::CursorTabs::OutOfView,
                cursors: None,
                specification_limits: Vec::new(),
                markers: Vec::new(),
                references: Vec::new(),
                comparison: Default::default(),
                expressions: &[],
                family_envelopes: &[],
                find_nearest: false,
                secondary: &[],
                right_margin: 14.0,
                y_ink: None,
                strips: None,
                standing: Default::default(),
            },
        );
    });
    let text = painted_text(&output);
    for name in &names {
        assert!(
            text.iter().any(|painted| painted == name),
            "{name} is missing from the hover readout"
        );
    }
}

#[test]
fn zooming_a_current_axis_leaves_the_volts_axis_of_its_strip_alone() {
    let mut model = model(&[
        ("V(out)", "V", [0.0, 1.0, 2.0]),
        ("I(load)", "A", [0.0, 1.0e-3, 2.0e-3]),
    ]);
    let current = trace(&model, "I(load)");
    model.arrangement = move_to_strip(&model, current, 0).expect("the volts strip takes amps");
    let pane = model.unit_panes().remove(0);
    let amps = &pane.secondary[0];
    let axes = [super::super::pane::SecondaryPlot {
        unit: amps.unit,
        traces: &amps.traces,
        expressions: &[],
        range: (0.0, 2.0e-3),
        slot: amps.slot,
        standing: Default::default(),
        markers: Vec::new(),
    }];
    let plot_rect = egui::Rect::from_min_max(egui::pos2(100.0, 50.0), egui::pos2(800.0, 450.0));
    let gutter = super::super::stack::Gutter {
        kept: 1,
        measured: 1,
        right: 60.0,
        ..super::super::stack::Gutter::plain(0.0, 64.0)
    };
    // Over the amps axis, on the plot's right edge.
    let pointer = egui::pos2(plot_rect.right() + 10.0, 250.0);
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, 1.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    };
    let ctx = egui::Context::default();
    let mut changes = Vec::new();
    frames(&ctx, pointer, vec![wheel], 4, |ui| {
        changes.extend(
            super::super::axes::secondary_axes(
                ui,
                &model,
                &axes,
                (plot_rect, gutter, 30.0),
                &Tokens::default(),
            )
            .ranges,
        );
    });
    assert!(!changes.is_empty(), "the wheel zooms the amps axis");
    assert!(
        changes
            .iter()
            .all(|(slot, _)| *slot == amps.slot && *slot != pane.slot),
        "only the amps axis' range moves: {changes:?}"
    );
    let (low, high) = changes[0].1.expect("a pinned range");
    assert!(high - low < 2.0e-3, "zoomed in: {low}..{high}");
}

/// The second axis stands on the plot's right edge, the third outside the
/// first axis' labels, the fourth outside the second: each column exactly
/// as wide as asked, none over the plot or another.
#[test]
fn a_strips_axes_stand_on_its_plots_edges_each_as_wide_as_its_labels() {
    use super::super::axes::{ADDED_AXES, column_rects};
    let plot = egui::Rect::from_min_max(egui::pos2(300.0, 40.0), egui::pos2(900.0, 400.0));
    let rects = column_rects(plot, 30.0, [42.0, 38.0, 51.0]);
    let [Some(right), Some(left), Some(outer)] = rects else {
        panic!("every measured axis has its column: {rects:?}");
    };
    assert_eq!(
        right.left(),
        plot.right(),
        "the second axis is the plot's right edge"
    );
    assert_eq!(right.width(), 42.0);
    assert_eq!(
        outer.left(),
        right.right(),
        "the fourth stands outside the second"
    );
    assert_eq!(outer.width(), 51.0);
    assert!(
        left.right() < plot.left() - 30.0 && left.right() > plot.left() - 30.0 - 16.0,
        "the third stands just outside the first axis' labels: {left:?}"
    );
    assert_eq!(left.width(), 38.0);
    let all = [right, left, outer];
    for (index, rect) in all.iter().enumerate() {
        assert!(
            !rect.intersects(plot.shrink(0.5)),
            "{rect:?} lies over the plot"
        );
        assert_eq!((rect.top(), rect.bottom()), (plot.top(), plot.bottom()));
        for other in &all[index + 1..] {
            assert!(
                !rect.shrink(0.5).intersects(*other),
                "{rect:?} overlaps {other:?}"
            );
        }
    }
    assert_eq!(
        column_rects(plot, 30.0, [0.0; ADDED_AXES]),
        [None; ADDED_AXES],
        "an axis with no width has no column"
    );
}

/// An axis not yet measured is never drawn into a column with no width,
/// and an axis that would squeeze the plot past its least width waits in
/// the strip's trace list while the ones before it keep their columns.
#[test]
fn a_strip_too_narrow_for_its_axes_leaves_the_outer_ones_out_and_draws_none_collapsed() {
    use super::super::axes::{AxisRoom, fit_axes};
    let room = AxisRoom {
        primary: 30.0,
        columns: [44.0, 40.0, 48.0],
        ..AxisRoom::default()
    };
    let wide = fit_axes(1600.0, (0.0, 64.0), room);
    assert_eq!((wide.kept, wide.measured), (3, 3));
    assert_eq!(
        wide.right,
        44.0 + 48.0,
        "the right axes take their own widths"
    );
    assert!(
        wide.left > 0.0,
        "the left axis takes room past the first axis' gutter"
    );

    let narrow = fit_axes(330.0, (0.0, 64.0), room);
    assert!(
        narrow.kept < 3,
        "a narrow strip keeps fewer axes: {narrow:?}"
    );
    assert_eq!(narrow.measured, 3, "the rest wait in the trace list");
    let plot = 330.0 - 64.0 - narrow.left - narrow.right.max(14.0);
    assert!(plot >= 165.0, "the plot keeps half the strip: {plot}");

    let unmeasured = fit_axes(1600.0, (0.0, 64.0), AxisRoom::default());
    assert_eq!(
        unmeasured,
        Default::default(),
        "nothing is reserved for an axis not measured"
    );
}

/// Drawn, an axis' labels stand in its own column right of the plot, and
/// an axis the gutter has no room for paints nothing at all.
#[test]
fn an_axis_paints_its_labels_inside_its_column_and_nothing_without_room() {
    let mut model = model(&[
        ("V(out)", "V", [0.0, 1.0, 2.0]),
        ("I(load)", "A", [0.0, 1.0e-3, 2.0e-3]),
    ]);
    let current = trace(&model, "I(load)");
    model.arrangement = move_to_strip(&model, current, 0).expect("the volts strip takes amps");
    let pane = model.unit_panes().remove(0);
    let amps = &pane.secondary[0];
    let axes = [super::super::pane::SecondaryPlot {
        unit: amps.unit,
        traces: &amps.traces,
        expressions: &[],
        range: (0.0, 2.0e-3),
        slot: amps.slot,
        standing: Default::default(),
        markers: Vec::new(),
    }];
    let plot_rect = egui::Rect::from_min_max(egui::pos2(100.0, 50.0), egui::pos2(700.0, 450.0));
    let draw = |kept: usize| {
        let gutter = super::super::stack::Gutter {
            kept,
            measured: 1,
            right: 60.0,
            ..super::super::stack::Gutter::plain(0.0, 64.0)
        };
        let ctx = egui::Context::default();
        rspice_ui_kit::fonts::install(&ctx);
        let mut room = None;
        let output = frames(&ctx, egui::pos2(5.0, 5.0), Vec::new(), 2, |ui| {
            room = Some(
                super::super::axes::secondary_axes(
                    ui,
                    &model,
                    &axes,
                    (plot_rect, gutter, 30.0),
                    &Tokens::default(),
                )
                .room,
            );
        });
        (output, room.expect("a pass"))
    };
    let (output, room) = draw(1);
    let width = room.columns[0];
    assert!(width > 20.0, "the column is as wide as its labels: {width}");
    let mut labels = 0;
    for shape in output.shapes.iter().map(|clipped| &clipped.shape) {
        if let egui::Shape::Text(text) = shape {
            let rect = text.visual_bounding_rect();
            assert!(
                rect.left() >= plot_rect.right() && rect.right() <= plot_rect.right() + width + 0.5,
                "{:?} stands outside its column: {rect:?}",
                text.galley.text()
            );
            labels += 1;
        }
    }
    assert!(
        labels >= 3,
        "the axis labels its ticks, the top one with its unit: {labels}"
    );

    let (output, room) = draw(0);
    assert_eq!(
        room.columns[0], width,
        "an axis without room is still measured"
    );
    assert!(
        painted_text(&output).is_empty(),
        "an axis without room paints nothing: {:?}",
        painted_text(&output)
    );
}

/// A click over a curve read on a strip's second axis finds that curve: its
/// value is hit where it is drawn, on its own axis, not where the first
/// axis would put it.
#[test]
fn a_click_over_a_curve_on_the_second_axis_finds_that_curve() {
    use rspice_ui_kit::plot::{SampleInterpolation, XScale};
    let model = model(&[
        ("V(out)", "V", [0.0, 2.5, 5.0]),
        ("I(R1)", "A", [1.5e-3, 1.5e-3, 1.5e-3]),
    ]);
    let index = |name: &str| {
        model
            .traces
            .iter()
            .position(|trace| trace.name == name)
            .expect("the curve is drawn")
    };
    let (volts, amps) = (index("V(out)"), index("I(R1)"));
    let first = [(volts, &model.traces[volts])];
    let second = vec![(vec![(amps, &model.traces[amps])], (0.0, 2.0e-3))];
    let rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 100.0));
    // Mid-record, V(out) is 2.5 V, drawn at y 50 over 0 to 5 V; I(R1) is
    // 1.5 mA, drawn at y 25 over 0 to 2 mA.
    let nearest = |pointer: f32| {
        crate::waves::pane::nearest_on_axes(
            &first,
            &second,
            (0.5e-3, Some(pointer)),
            rect,
            (XScale::Linear, (0.0, 5.0)),
            SampleInterpolation::Linear,
        )
        .map(|trace| trace.name.clone())
    };
    assert_eq!(nearest(27.0).as_deref(), Some("I(R1)"));
    assert_eq!(nearest(52.0).as_deref(), Some("V(out)"));
}
