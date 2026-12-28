//! A unit pane's curves plotted against another signal, in a strip of their
//! own after the strip drawn against time: the pane's menu makes it, its one
//! horizontal axis is the signal, the sheet's bar carries its tools and the
//! span of time it draws while the reader works in it, its cursor points are
//! the time cursors, and the project and saved views keep it.

use super::conversion::{click, find, texts};
use super::lanes::{frame, theme_context};
use super::*;
use egui::epaint::ClippedShape;
use rspice_results::visualization_document::Abscissa;
use rspice_results_ui::session::XyStrip;
use std::f64::consts::PI;

const OMEGA: f64 = 2.0 * PI * 1.0e3;
const PHI: f64 = PI / 3.0;

/// A 1 kHz transient over one period with V(b) leading V(a) by 60°.
fn lissajous_host() -> ResultsTestHost {
    let time: Vec<f64> = (0..=400).map(|step| f64::from(step) * 2.5e-6).collect();
    let a: Vec<f64> = time.iter().map(|t| (OMEGA * t).sin()).collect();
    let b: Vec<f64> = time.iter().map(|t| (OMEGA * t + PHI).sin()).collect();
    let mut run = crate::state::SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(a)", time.clone(), a, "#fff").with_unit("V"),
            RetainedTrace::new("V(b)", time, b, "#fff").with_unit("V"),
        ]),
    );
    run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
        .expect("legacy provenance");
    run.restore_lifecycle(crate::state::SimulationRunLifecycle::Imported, 0.0)
        .expect("an imported lifecycle");
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state
}

fn signal(name: &str) -> Abscissa {
    Abscissa::Signal {
        name: name.to_owned(),
    }
}

/// Plot the first strip's `unit` curves against `abscissa`, as the pane's
/// menu does.
fn open_strip(state: &mut ResultsTestHost, unit: &str, abscissa: Abscissa) {
    let analysis = super::lanes::strip(state)[0].analysis_key;
    state
        .results
        .results
        .session
        .xy_strips
        .push(XyStrip::new(analysis, unit, abscissa));
}

fn strips(state: &ResultsTestHost) -> &[XyStrip] {
    &state.results.results.session.xy_strips
}

/// The filled triangles a frame painted in `color`: the arrowheads.
fn arrowheads(shapes: &[ClippedShape], color: egui::Color32) -> Vec<Vec<egui::Pos2>> {
    fn walk(shape: &egui::Shape, color: egui::Color32, out: &mut Vec<Vec<egui::Pos2>>) {
        match shape {
            egui::Shape::Path(path)
                if path.closed && path.points.len() == 3 && path.fill == color =>
            {
                out.push(path.points.clone());
            }
            egui::Shape::Vec(inner) => inner.iter().for_each(|shape| walk(shape, color, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in shapes {
        walk(&clipped.shape, color, &mut out);
    }
    out
}

/// The filled circles a frame painted in `color`, by centre.
fn dots(shapes: &[ClippedShape], color: egui::Color32) -> Vec<egui::Pos2> {
    fn walk(shape: &egui::Shape, color: egui::Color32, out: &mut Vec<egui::Pos2>) {
        match shape {
            egui::Shape::Circle(circle) if circle.fill == color || circle.stroke.color == color => {
                out.push(circle.center);
            }
            egui::Shape::Vec(inner) => inner.iter().for_each(|shape| walk(shape, color, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in shapes {
        walk(&clipped.shape, color, &mut out);
    }
    out
}

/// Where the frame painted the volts pane's unit tag: the topmost "V".
/// A point on the top volts pane's header band clear of its controls, where
/// its context menu opens.
fn volts_pane_band(ctx: &egui::Context, state: &mut ResultsTestHost) -> egui::Pos2 {
    frame(ctx, state, Vec::new());
    controls_named(ctx, state, "V pane")
        .into_iter()
        .min_by(|a, b| a.top().total_cmp(&b.top()))
        .map(|band| band.center())
        .expect("the volts pane has a header band")
}

fn painted_texts(ctx: &egui::Context, state: &mut ResultsTestHost) -> Vec<(String, egui::Rect)> {
    frame(ctx, state, Vec::new());
    texts(&frame(ctx, state, Vec::new()))
}

/// Drag the pointer from `from` to `to` across the frames egui needs.
fn drag(ctx: &egui::Context, state: &mut ResultsTestHost, from: egui::Pos2, to: egui::Pos2) {
    let button = |at: egui::Pos2, pressed: bool| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    frame(ctx, state, vec![egui::Event::PointerMoved(from)]);
    frame(ctx, state, vec![button(from, true)]);
    for step in 1..=8 {
        let at = from + (to - from) * (step as f32 / 8.0);
        frame(ctx, state, vec![egui::Event::PointerMoved(at)]);
    }
    frame(ctx, state, vec![button(to, false)]);
}

/// `text` read as an axis tick: a number under its own engineering prefix
/// (`500m`), its minus the typographic one.
fn tick(text: &str) -> Option<f64> {
    let text = text.replace('\u{2212}', "-");
    let (number, scale) = match text.chars().last()? {
        'f' => (&text[..text.len() - 1], 1.0e-15),
        'p' => (&text[..text.len() - 1], 1.0e-12),
        'n' => (&text[..text.len() - 1], 1.0e-9),
        '\u{b5}' => (&text[..text.len() - '\u{b5}'.len_utf8()], 1.0e-6),
        'm' => (&text[..text.len() - 1], 1.0e-3),
        'k' => (&text[..text.len() - 1], 1.0e3),
        'M' => (&text[..text.len() - 1], 1.0e6),
        'G' => (&text[..text.len() - 1], 1.0e9),
        _ => (text.as_str(), 1.0),
    };
    number.parse::<f64>().ok().map(|value| value * scale)
}

/// The top of the strip whose header reads `subtitle`.
fn strip_top(painted: &[(String, egui::Rect)], subtitle: &str) -> f32 {
    painted
        .iter()
        .find(|(text, _)| text == subtitle)
        .map(|(_, rect)| rect.top())
        .unwrap_or_else(|| panic!("a strip header reads {subtitle:?}: {painted:?}"))
}

/// The time strip's pane header offers the strip's signals; choosing V(a)
/// adds a strip after it, its legend row naming what it is drawn against
/// ("vs V(a)"), whose ruler names V(a) and its unit; it is the strip the
/// reader works in. That caption chooses again, choosing what is already
/// shown makes nothing twice, and the strip's rows' menu takes it away.
#[test]
fn the_panes_menu_makes_a_strip_against_a_signal_and_its_x_axis_chooses_again() {
    let mut state = lissajous_host();
    let ctx = theme_context();
    let painted = painted_texts(&ctx, &mut state);
    assert!(
        !painted.iter().any(|(text, _)| text.starts_with("vs ")),
        "a result drawn against time alone has no strip against a signal: {painted:?}"
    );

    let unit = volts_pane_band(&ctx, &mut state);
    click(&ctx, &mut state, unit, egui::PointerButton::Secondary);
    assert!(
        texts(&frame(&ctx, &mut state, Vec::new()))
            .iter()
            .any(|(text, _)| text == "Plot the V curves against"),
        "the header's context menu offers what the curves are plotted against"
    );
    let item = find(&ctx, &mut state, "V(a)");
    click(&ctx, &mut state, item, egui::PointerButton::Primary);
    let analysis = super::lanes::strip(&mut state)[0].analysis_key;
    assert_eq!(
        strips(&state),
        [XyStrip::new(analysis, "V", signal("V(a)"))]
    );
    assert_eq!(
        state.results.results.session.active_xy_strip(),
        Some(0),
        "the strip made is the one the bar's tools act on"
    );
    let painted = painted_texts(&ctx, &mut state);
    let top = strip_top(&painted, "vs V(a)");
    let x_label = painted
        .iter()
        .find(|(text, rect)| text == "V(a) \u{b7} V" && rect.top() > top)
        .map(|(_, rect)| rect.center())
        .unwrap_or_else(|| panic!("the ruler names the abscissa and its unit: {painted:?}"));

    // The pane's menu again, on V(a): the strip already shows it.
    let unit = volts_pane_band(&ctx, &mut state);
    click(&ctx, &mut state, unit, egui::PointerButton::Secondary);
    let item = find(&ctx, &mut state, "V(a)");
    click(&ctx, &mut state, item, egui::PointerButton::Primary);
    assert_eq!(
        strips(&state).len(),
        1,
        "a plot shown once is not made twice"
    );

    // The ruler's caption chooses what this strip is plotted against.
    click(&ctx, &mut state, x_label, egui::PointerButton::Primary);
    let item = find(&ctx, &mut state, "V(b)");
    click(&ctx, &mut state, item, egui::PointerButton::Primary);
    assert_eq!(
        strips(&state),
        [XyStrip::new(analysis, "V", signal("V(b)"))]
    );

    // No row of the strip carries a control: its rows' menu closes it. The
    // strip against the signal is drawn after the time strip.
    assert!(
        controls_named(&ctx, &mut state, "Close strip").is_empty(),
        "the strip draws no close button"
    );
    frame(&ctx, &mut state, Vec::new());
    let band = controls_named(&ctx, &mut state, "V pane")
        .into_iter()
        .max_by(|a, b| a.top().total_cmp(&b.top()))
        .expect("the strip against a signal has a legend row");
    click(
        &ctx,
        &mut state,
        band.center(),
        egui::PointerButton::Secondary,
    );
    let close = find(&ctx, &mut state, "Close strip");
    click(&ctx, &mut state, close, egui::PointerButton::Primary);
    assert!(strips(&state).is_empty());
    assert_eq!(
        state.results.results.session.active_xy_strip(),
        None,
        "the bar's tools go back to the strip drawn against time"
    );
}

/// Where each control the frame publishes as `name` stands.
fn controls_named(ctx: &egui::Context, state: &mut ResultsTestHost, name: &str) -> Vec<egui::Rect> {
    ctx.enable_accesskit();
    frame(ctx, state, Vec::new());
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            super::lanes::FRAME,
        )),
        ..Default::default()
    };
    let output = ctx.run_headless(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state.results_parts()));
    });
    output
        .platform_output
        .accesskit_update
        .map(|update| {
            update
                .nodes
                .iter()
                .filter(|(_, node)| node.label() == Some(name))
                .filter_map(|(_, node)| node.bounds())
                .map(|bounds| {
                    egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One frame of the Waves sheet with its bar over the strips, as the
/// Results sheet draws them.
fn sheet_frame(
    ctx: &egui::Context,
    state: &mut ResultsTestHost,
    events: Vec<egui::Event>,
) -> Vec<ClippedShape> {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            super::lanes::FRAME,
        )),
        events,
        ..Default::default()
    };
    ctx.run_headless(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            super::super::super::show_sheet_bar(ui, &mut state.results_parts(), None);
            show(ui, &mut state.results_parts());
        });
    })
    .shapes
}

/// Click `button` on `at` of the sheet with its bar, across the frames egui
/// needs to see it.
fn sheet_click(
    ctx: &egui::Context,
    state: &mut ResultsTestHost,
    at: egui::Pos2,
    button: egui::PointerButton,
) {
    let press = |pressed: bool| egui::Event::PointerButton {
        pos: at,
        button,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    sheet_frame(ctx, state, vec![egui::Event::PointerMoved(at)]);
    sheet_frame(ctx, state, vec![press(true)]);
    sheet_frame(ctx, state, vec![press(false)]);
}

fn sheet_texts(ctx: &egui::Context, state: &mut ResultsTestHost) -> Vec<(String, egui::Rect)> {
    sheet_frame(ctx, state, Vec::new());
    texts(&sheet_frame(ctx, state, Vec::new()))
}

/// A control of the sheet with its bar, as it publishes itself.
#[derive(Debug, Clone, Copy)]
struct Published {
    rect: egui::Rect,
    on: bool,
    enabled: bool,
}

/// The control the sheet with its bar publishes as `name`, if it draws one.
fn sheet_control(
    ctx: &egui::Context,
    state: &mut ResultsTestHost,
    name: &str,
) -> Option<Published> {
    ctx.enable_accesskit();
    sheet_frame(ctx, state, Vec::new());
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            super::lanes::FRAME,
        )),
        ..Default::default()
    };
    let output = ctx.run_headless(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            super::super::super::show_sheet_bar(ui, &mut state.results_parts(), None);
            show(ui, &mut state.results_parts());
        });
    });
    output.platform_output.accesskit_update.and_then(|update| {
        update.nodes.iter().find_map(|(_, node)| {
            let bounds = node.bounds()?;
            (node.label() == Some(name) && node.role() != egui::accesskit::Role::Label).then(|| {
                Published {
                    rect: egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                    on: node.toggled() == Some(egui::accesskit::Toggled::True),
                    enabled: !node.is_disabled(),
                }
            })
        })
    })
}

/// Work in the strip whose legend row names `against`: a press on it makes
/// it the strip the bar's tools act on.
fn work_in(ctx: &egui::Context, state: &mut ResultsTestHost, against: &str) {
    let painted = sheet_texts(ctx, state);
    let row = painted
        .iter()
        .find(|(text, _)| text == against)
        .map(|(_, rect)| rect.center())
        .unwrap_or_else(|| panic!("a strip's legend row names {against:?}: {painted:?}"));
    sheet_click(ctx, state, row, egui::PointerButton::Primary);
    assert!(
        state.results.results.session.active_xy_strip().is_some(),
        "a press on the strip makes it the one worked in"
    );
}

/// What the bar's X scale toggle is published as.
const LOG_X: &str = "Logarithmic X axis";

/// The bar's X scale toggle reads the abscissa of the strip the reader
/// works in over decades and back; a signed abscissa refuses it. The strip
/// keeps its choice, and no row of the strip carries the toggle.
#[test]
fn the_bars_scale_toggle_reads_the_abscissa_over_decades() {
    // A diode's current against its voltage, which never goes negative.
    let time: Vec<f64> = (0..=200).map(|step| f64::from(step) * 1.0e-6).collect();
    let volts: Vec<f64> = time.iter().map(|t| 1.0e-3 + 0.7 * t / 200.0e-6).collect();
    let amps: Vec<f64> = volts
        .iter()
        .map(|v| 1.0e-14 * ((v / 0.025).exp() - 1.0))
        .collect();
    let mut run = crate::state::SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(d)", time.clone(), volts, "#fff").with_unit("V"),
            RetainedTrace::new("I(D1)", time, amps, "#fff").with_unit("A"),
        ]),
    );
    run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
        .expect("legacy provenance");
    run.restore_lifecycle(crate::state::SimulationRunLifecycle::Imported, 0.0)
        .expect("an imported lifecycle");
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    open_strip(&mut state, "A", signal("V(d)"));
    let ctx = theme_context();
    work_in(&ctx, &mut state, "vs V(d)");
    let painted = sheet_texts(&ctx, &mut state);
    let top = strip_top(&painted, "vs V(d)");
    assert_eq!(
        painted
            .iter()
            .filter(|(text, rect)| text == "log X" && rect.top() > top - 10.0)
            .count(),
        0,
        "no row of the strip carries the X scale toggle: {painted:?}"
    );
    let off = sheet_control(&ctx, &mut state, LOG_X).expect("the bar carries the X scale toggle");
    assert!(!off.on && off.enabled, "unlit and offered: {off:?}");
    sheet_click(
        &ctx,
        &mut state,
        off.rect.center(),
        egui::PointerButton::Primary,
    );
    assert!(
        strips(&state)[0].log_x,
        "the toggle reads V(d) over decades"
    );
    let painted = sheet_texts(&ctx, &mut state);
    assert!(
        painted
            .iter()
            .all(|(text, _)| text != "LIN" && text != "LOG"),
        "{painted:?}"
    );
    assert!(
        painted
            .iter()
            .any(|(text, rect)| rect.top() > top
                && (text == "1m" || text == "10m" || text == "100m")),
        "decade ticks along the abscissa: {painted:?}"
    );
    let on = sheet_control(&ctx, &mut state, LOG_X).expect("the bar keeps the toggle");
    assert!(
        on.on,
        "the toggle is lit while the abscissa reads in decades"
    );
    sheet_click(
        &ctx,
        &mut state,
        on.rect.center(),
        egui::PointerButton::Primary,
    );
    assert!(!strips(&state)[0].log_x);

    // The Lissajous figure's V(a) swings negative, so its ruler stays linear.
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    work_in(&ctx, &mut state, "vs V(a)");
    let refused =
        sheet_control(&ctx, &mut state, LOG_X).expect("the bar carries the X scale toggle");
    assert!(!refused.enabled, "a signed abscissa refuses decades");
    sheet_click(
        &ctx,
        &mut state,
        refused.rect.center(),
        egui::PointerButton::Primary,
    );
    assert!(!strips(&state)[0].log_x);
}

/// The bar's maximize stands the strip the reader works in alone on the
/// sheet, the strip drawn against time with the rest put away, and restores
/// every strip again.
#[test]
fn the_bars_maximize_stands_the_strip_against_a_signal_alone() {
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    let ctx = theme_context();
    let tags =
        |painted: &[(String, egui::Rect)]| painted.iter().filter(|(text, _)| text == "TR").count();
    assert_eq!(
        tags(&sheet_texts(&ctx, &mut state)),
        2,
        "the time strip and the strip against V(a) each start with the tag"
    );
    work_in(&ctx, &mut state, "vs V(a)");
    let maximize = sheet_control(&ctx, &mut state, "Maximize strip").expect("the bar can maximize");
    sheet_click(
        &ctx,
        &mut state,
        maximize.rect.center(),
        egui::PointerButton::Primary,
    );
    assert_eq!(state.results.results.session.maximized_xy_strip(), Some(0));
    let painted = sheet_texts(&ctx, &mut state);
    assert_eq!(tags(&painted), 1, "the strip stands alone: {painted:?}");
    strip_top(&painted, "vs V(a)");

    let restore = sheet_control(&ctx, &mut state, "Restore strips").expect("the bar restores");
    sheet_click(
        &ctx,
        &mut state,
        restore.rect.center(),
        egui::PointerButton::Primary,
    );
    assert_eq!(state.results.results.session.maximized_xy_strip(), None);
    assert_eq!(tags(&sheet_texts(&ctx, &mut state)), 2);
}

/// Maximizing the time strip stands it alone: the strip drawn against a
/// signal steps aside with the rest, and restoring brings it back.
#[test]
fn a_maximized_time_strip_stands_alone_without_its_strips_against_a_signal() {
    let mut state = lissajous_host();
    let ctx = theme_context();
    open_strip(&mut state, "V", signal("V(a)"));
    strip_top(&painted_texts(&ctx, &mut state), "vs V(a)");
    let analysis = super::lanes::strip(&mut state)[0].analysis_key;

    rspice_results_ui::waves::stack::toggle_maximized_strip(
        &mut state.results.results.session,
        analysis,
    );
    let painted = painted_texts(&ctx, &mut state);
    assert!(
        !painted.iter().any(|(text, _)| text.starts_with("vs ")),
        "a maximized time strip draws no strip against a signal: {painted:?}"
    );
    assert_eq!(
        state.results.results.session.active_xy_strip(),
        None,
        "the strip standing alone is the one worked in"
    );

    rspice_results_ui::waves::stack::toggle_maximized_strip(
        &mut state.results.results.session,
        analysis,
    );
    strip_top(&painted_texts(&ctx, &mut state), "vs V(a)");
}

/// Making a strip against a signal leaves the strip drawn against time
/// with every curve, its legend and its time axis, and closing it leaves
/// the frame exactly as it was before.
#[test]
fn making_or_closing_a_strip_against_a_signal_leaves_the_time_strip_as_it_was() {
    let mut state = lissajous_host();
    let ctx = theme_context();
    let before = painted_texts(&ctx, &mut state);
    let before_shapes = frame(&ctx, &mut state, Vec::new());
    // What reads the time strip, but for the ticks of its value axes and
    // the unit at their head, which follow its height: its header, legend,
    // ruler and time ticks.
    let on_value_axis = |text: &str| {
        let number = text.strip_suffix('V').unwrap_or(text).trim_end();
        number.is_empty() || tick(number).is_some()
    };
    let time_strip = |painted: &[(String, egui::Rect)], bottom: f32| {
        let mut read: Vec<String> = painted
            .iter()
            .filter(|(text, rect)| rect.bottom() <= bottom && !on_value_axis(text))
            .map(|(text, _)| text.clone())
            .collect();
        read.sort();
        read
    };
    let whole = time_strip(&before, f32::INFINITY);

    open_strip(&mut state, "V", signal("V(a)"));
    let during = painted_texts(&ctx, &mut state);
    let top = strip_top(&during, "vs V(a)");
    assert_eq!(time_strip(&during, top), whole);
    assert!(
        during
            .iter()
            .filter(|(_, rect)| rect.bottom() <= top)
            .all(|(text, _)| !text.starts_with("vs ")),
        "the time strip says nothing of the strip after it"
    );

    state.results.results.session.xy_strips.clear();
    frame(&ctx, &mut state, Vec::new());
    let after = frame(&ctx, &mut state, Vec::new());
    assert_eq!(
        format!("{after:?}"),
        format!("{before_shapes:?}"),
        "closing the strip leaves the frame as it was"
    );
}

/// What the bar's span box is published as.
const SPAN: &str = super::super::SPAN_BOX_NAME;

/// The bar's span field narrows the curve to the time it names: typed
/// "0 … 250u", the strip draws the first quarter period alone, where V(a)
/// never goes negative. The field stands on the bar while the reader works
/// in the strip, and no row of the strip carries it.
#[test]
fn the_span_field_clips_the_curve_to_the_time_it_names() {
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    let ctx = theme_context();
    let negative_ticks = |painted: &[(String, egui::Rect)], top: f32| {
        painted
            .iter()
            .filter(|(text, rect)| rect.top() > top && tick(text).is_some_and(|value| value < 0.0))
            .count()
    };
    assert!(
        sheet_control(&ctx, &mut state, SPAN).is_none(),
        "the bar has no span field before the reader works in the strip"
    );
    work_in(&ctx, &mut state, "vs V(a)");
    let painted = sheet_texts(&ctx, &mut state);
    let top = strip_top(&painted, "vs V(a)");
    assert!(
        negative_ticks(&painted, top) > 0,
        "a whole period spans ±1 V"
    );
    let end = sheet_control(&ctx, &mut state, SPAN)
        .unwrap_or_else(|| panic!("the bar carries the span field: {painted:?}"));
    assert!(
        end.rect.bottom() < top,
        "the field stands on the bar, over the strips: {end:?}"
    );
    assert!(
        reading(&painted, end.rect) == Some("0 \u{2026} 1 ms"),
        "the field reads the whole record as the details panel's range fields write it: \
         {painted:?}"
    );

    type_into(&ctx, &mut state, end.rect.center(), "0 \u{2026} 250u");
    assert_eq!(strips(&state)[0].sweep_range, Some((0.0, 250.0e-6)));
    let painted = sheet_texts(&ctx, &mut state);
    assert_eq!(negative_ticks(&painted, top), 0, "{painted:?}");
    assert!(
        reading(&painted, end.rect) == Some("0 \u{2026} 250 \u{b5}s"),
        "the field reads the span it draws: {painted:?}"
    );

    // Working in the strip drawn against time, the bar has no span field.
    let time = painted
        .iter()
        .filter(|(text, rect)| text == "V(b)" && rect.bottom() < top)
        .map(|(_, rect)| rect.center())
        .next()
        .unwrap_or_else(|| panic!("the time strip's legend names V(b): {painted:?}"));
    sheet_click(
        &ctx,
        &mut state,
        time + egui::vec2(0.0, 80.0),
        egui::PointerButton::Primary,
    );
    assert_eq!(state.results.results.session.active_xy_strip(), None);
    assert!(sheet_control(&ctx, &mut state, SPAN).is_none());
}

/// The span box reads an interval as the details panel's range fields do,
/// holds it inside the record, takes empty text and the whole record for no
/// span, and refuses text that does not read or a span that runs backwards.
#[test]
fn a_typed_span_reads_as_an_interval_inside_the_record() {
    use super::super::typed_span;
    let record = (0.0, 1.0e-3);
    assert_eq!(
        typed_span("250u \u{2026} 750 \u{b5}s", "s", record),
        Ok(Some((250.0e-6, 750.0e-6)))
    );
    assert_eq!(
        typed_span("0 .. 0.5ms", "s", record),
        Ok(Some((0.0, 0.5e-3)))
    );
    // Past the record's ends is the record's end; the whole record is none.
    assert_eq!(typed_span("-1 \u{2026} 2", "s", record), Ok(None));
    assert_eq!(typed_span("0 \u{2026} 1 ms", "s", record), Ok(None));
    assert_eq!(typed_span("  ", "s", record), Ok(None));
    assert!(typed_span("600u \u{2026} 400u", "s", record).is_err());
    assert!(typed_span("later", "s", record).is_err());
    assert_eq!(
        typed_span("2 \u{2026} 3", "s", record).unwrap_err(),
        "The record runs over 0 \u{2026} 1 ms."
    );
}

/// The text painted inside `rect`: what a box on the bar reads.
fn reading(painted: &[(String, egui::Rect)], rect: egui::Rect) -> Option<&str> {
    painted
        .iter()
        .find(|(_, at)| rect.contains(at.center()))
        .map(|(text, _)| text.as_str())
}

/// Click the text box at `at` on the sheet with its bar, replace what it
/// holds with `text` and press Enter.
fn type_into(ctx: &egui::Context, state: &mut ResultsTestHost, at: egui::Pos2, text: &str) {
    sheet_click(ctx, state, at, egui::PointerButton::Primary);
    let key = |key: egui::Key, modifiers: egui::Modifiers| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    sheet_frame(
        ctx,
        state,
        vec![key(egui::Key::A, egui::Modifiers::COMMAND)],
    );
    sheet_frame(ctx, state, vec![egui::Event::Text(text.to_owned())]);
    sheet_frame(
        ctx,
        state,
        vec![key(egui::Key::Enter, egui::Modifiers::NONE)],
    );
}

/// Following, the strip draws the window the time strip shows: zoomed to the
/// first quarter period, where V(a) never goes negative, the strip draws that
/// quarter and its field reads it. Typing a span stops following, and the
/// strip draws the span typed.
#[test]
fn a_following_strip_draws_the_window_the_time_strip_shows() {
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    let ctx = theme_context();
    let negative_ticks = |painted: &[(String, egui::Rect)], top: f32| {
        painted
            .iter()
            .filter(|(text, rect)| rect.top() > top && tick(text).is_some_and(|value| value < 0.0))
            .count()
    };
    work_in(&ctx, &mut state, "vs V(a)");
    let painted = sheet_texts(&ctx, &mut state);
    let top = strip_top(&painted, "vs V(a)");
    let follow = painted
        .iter()
        .find(|(text, rect)| text == "Follow" && rect.bottom() < top)
        .map(|(_, rect)| rect.center())
        .unwrap_or_else(|| panic!("the bar offers to follow: {painted:?}"));
    assert!(
        !strips(&state)[0].follow_view,
        "a new strip does not follow"
    );
    sheet_click(&ctx, &mut state, follow, egui::PointerButton::Primary);
    assert!(strips(&state)[0].follow_view);

    let analysis = super::lanes::strip(&mut state)[0].analysis_key;
    rspice_results_ui::waves::stack::set_shared_x_view(
        &mut state.results.results.session,
        analysis,
        Some((0.0, 250.0e-6)),
    );
    let painted = sheet_texts(&ctx, &mut state);
    assert_eq!(negative_ticks(&painted, top), 0, "{painted:?}");
    let end = sheet_control(&ctx, &mut state, SPAN).expect("the bar carries the span field");
    assert!(
        reading(&painted, end.rect) == Some("0 \u{2026} 250 \u{b5}s"),
        "the field reads the window it follows: {painted:?}"
    );
    assert_eq!(
        strips(&state)[0].sweep_range,
        None,
        "following keeps no span of its own"
    );

    // Typed, the span is the strip's own again and it follows no longer.
    type_into(&ctx, &mut state, end.rect.center(), "0 \u{2026} 500u");
    assert!(
        !strips(&state)[0].follow_view,
        "typing a span stops following"
    );
    assert_eq!(strips(&state)[0].sweep_range, Some((0.0, 500.0e-6)));
    let painted = sheet_texts(&ctx, &mut state);
    assert!(
        negative_ticks(&painted, top) > 0,
        "half a period spans ±1 V"
    );
}

/// Cursor A's point is taken hold of and dragged along the curve to where
/// B stands, half a period on: A moves to that instant. Moving A in time, as
/// the time strip does, moves the point along the curve to the closed form.
#[test]
fn dragging_a_cursor_point_moves_a_in_time_and_moving_a_moves_the_point() {
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    super::lanes::place_cursors(&mut state, Some(0.25e-3), Some(0.5e-3));
    let ctx = theme_context();
    let tokens = crate::ui::tokens::Tokens::get(&ctx);
    let top = strip_top(&painted_texts(&ctx, &mut state), "vs V(a)");
    let shapes = frame(&ctx, &mut state, Vec::new());
    let on_figure = |color| {
        dots(&shapes, color)
            .into_iter()
            .filter(|point| point.y > top)
            .collect::<Vec<_>>()
    };
    let a = on_figure(tokens.color.canvas_cursor_a);
    let b = on_figure(tokens.color.canvas_cursor_b);
    assert_eq!(
        (a.len(), b.len()),
        (1, 1),
        "one point per cursor on the figure"
    );
    drag(&ctx, &mut state, a[0], b[0]);
    // The sample nearest B's point is the one at half a period.
    assert_eq!(
        state.results.results.session.cursors.a,
        Some(f64::from(200) * 2.5e-6)
    );
    assert_eq!(state.results.results.session.cursors.b, Some(0.5e-3));

    // A moved in time to an eighth of a period stands at sin(π/4) against
    // sin(π/4 + π/3).
    state.results.results.session.cursors.a = Some(0.125e-3);
    let painted: Vec<String> = painted_texts(&ctx, &mut state)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert!(
        painted
            .iter()
            .any(|text| text.starts_with("A \u{b7} t 125.0 ")
                && text.ends_with("s \u{b7} V(a) 707 mV \u{b7} 966 mV")),
        "{painted:?}"
    );
}

/// A Lissajous figure carries sparse arrowheads in its own colour, all on
/// the plot, and its reverse traversal points them the other way.
#[test]
fn a_lissajous_figure_carries_arrows_the_way_time_runs() {
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    let ctx = theme_context();
    frame(&ctx, &mut state, Vec::new());
    let shapes = frame(&ctx, &mut state, Vec::new());
    let color = super::lanes::strip(&mut state)[0]
        .traces
        .iter()
        .find(|trace| trace.name == "V(b)")
        .expect("V(b) is plotted")
        .color;
    let arrows = arrowheads(&shapes, color);
    assert!(
        (3..=24).contains(&arrows.len()),
        "an ellipse a few hundred points round carries a few arrows: {}",
        arrows.len()
    );
    // V(b) leads V(a), so the figure is travelled clockwise, as x = sin t,
    // y = cos t is: from (0, 0.87) at t = 0 both rise. On a screen whose Y
    // grows downward a clockwise turn has a positive cross product, and the
    // tip of every arrow turns about the figure's centre that way.
    let centre = arrows
        .iter()
        .flatten()
        .fold(egui::Vec2::ZERO, |sum, point| sum + point.to_vec2())
        / (arrows.len() * 3) as f32;
    for arrow in &arrows {
        let base = (arrow[1].to_vec2() + arrow[2].to_vec2()) * 0.5;
        let forward = arrow[0].to_vec2() - base;
        let radius = base - centre;
        let turn = radius.x * forward.y - radius.y * forward.x;
        assert!(turn > 0.0, "an arrow at {base:?} turns the wrong way");
    }
}

/// Cursor A at a quarter period stands where sin(ωt) = 1: its tag reads the
/// instant, V(a) = 1 V and V(b) = sin(π/2 + π/3) = 500 mV, the closed form,
/// each to the axis' millivolt and the instant at the reader's four digits.
#[test]
fn a_cursor_on_the_figure_reads_the_instant_and_both_coordinates() {
    let mut state = lissajous_host();
    open_strip(&mut state, "V", signal("V(a)"));
    super::lanes::place_cursors(&mut state, Some(0.25e-3), Some(0.5e-3));
    let ctx = theme_context();
    let painted: Vec<String> = painted_texts(&ctx, &mut state)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert!(
        painted
            .iter()
            .any(|text| text.starts_with("A \u{b7} t 250.0 ")
                && text.ends_with("s \u{b7} V(a) 1.000 V \u{b7} 500 mV")),
        "{painted:?}"
    );
    // At half a period sin(ωt) is 1.2e-16 V, which the ±1.08 V axis
    // resolves as 0 V, and sin(π + π/3) = −√3/2 reads −866 mV, both to the
    // axis' millivolt.
    assert!(
        painted
            .iter()
            .any(|text| text.starts_with("B \u{b7} t 500.0 ")
                && text.ends_with("s \u{b7} V(a) 0 V \u{b7} \u{2212}866 mV")),
        "{painted:?}"
    );
}

/// The quick view's strips are the project's: kept by the run's working
/// view, span and all, and drawn again when the project is reopened.
#[test]
fn the_project_keeps_a_strip_against_a_signal_and_its_span() {
    let mut state = lissajous_host();
    state.quick_frame();
    open_strip(&mut state, "V", signal("V(a)"));
    state.results.results.session.xy_strips[0].sweep_range = Some((0.25e-3, 0.75e-3));
    let analysis = super::lanes::strip(&mut state)[0].analysis_key;
    state.quick_frame();
    let mut reopened = state.reopened();
    reopened.quick_frame();
    let mut expected = XyStrip::new(analysis, "V", signal("V(a)"));
    expected.sweep_range = Some((0.25e-3, 0.75e-3));
    assert_eq!(strips(&reopened), [expected]);
}

/// A saved view keeps its strip against a signal, the strip's span and
/// whether it follows the time strip, draws them when shown, keeps a change
/// made inside it, and hands the quick view its own strip back when it is
/// left.
#[test]
fn a_saved_view_keeps_its_strip_against_a_signal_and_the_span() {
    use super::super::super::persistent_document::{
        capture_pane_presentation, project_pane_presentation, projection,
    };
    use super::expression_units::{document_frame, save_single_pane_view};
    let mut state = lissajous_host();
    state.quick_frame();
    open_strip(&mut state, "V", signal("V(a)"));
    state.results.results.session.xy_strips[0].sweep_range = Some((0.0, 0.5e-3));
    state.quick_frame();
    let document_id = save_single_pane_view(&mut state);
    let kept = |state: &ResultsTestHost| {
        state
            .model
            .workspace
            .content
            .visualization_document(document_id)
            .expect("the project keeps the document")
            .xy_plots()
            .iter()
            .map(|plot| {
                (
                    plot.unit.clone(),
                    plot.abscissa.text().to_owned(),
                    plot.sweep_range.map(|range| (range.minimum, range.maximum)),
                    plot.follow_sweep_view,
                    plot.log_abscissa,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kept(&state),
        [(
            "V".to_owned(),
            "V(a)".to_owned(),
            Some((0.0, 0.5e-3)),
            false,
            false
        )]
    );
    document_frame(&mut state, document_id);

    // Inside the view's frame, between its projection and its capture, the
    // reader plots against V(b) instead, over the second half period, and
    // has the strip follow the time strip's window.
    let pane = projection(state.results_reads(), document_id)
        .expect("the document projects")
        .pages[0]
        .panes[0]
        .clone();
    let viewer = crate::workbench::ResultViewer::from_viewer_document_id(&pane.viewer_id)
        .expect("the pane names a Results viewer");
    project_pane_presentation(&mut state.results_parts(), &pane, viewer)
        .expect("the pane projects onto its strip");
    {
        let strip = &mut state.results.results.session.xy_strips[0];
        strip.abscissa = signal("V(b)");
        strip.sweep_range = Some((0.5e-3, 1.0e-3));
        strip.follow_view = true;
        strip.log_x = true;
    }
    capture_pane_presentation(&mut state.results_parts(), &pane, viewer);
    assert_eq!(
        kept(&state),
        [(
            "V".to_owned(),
            "V(b)".to_owned(),
            Some((0.5e-3, 1.0e-3)),
            true,
            true
        )]
    );
    let reloaded: rspice_results::visualization_document::VisualizationDocument =
        serde_json::from_str(
            &serde_json::to_string(
                state
                    .model
                    .workspace
                    .content
                    .visualization_document(document_id)
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(reloaded.xy_plots()[0].abscissa, signal("V(b)"));
    assert!(reloaded.xy_plots()[0].follow_sweep_view);
    assert!(reloaded.xy_plots()[0].log_abscissa);

    state.quick_frame();
    let held = |state: &ResultsTestHost| {
        strips(state)
            .iter()
            .map(|strip| {
                (
                    strip.abscissa.text().to_owned(),
                    strip.sweep_range,
                    strip.follow_view,
                    strip.log_x,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        held(&state),
        [("V(a)".to_owned(), Some((0.0, 0.5e-3)), false, false)],
        "the quick view has its strip back"
    );
    // Shown again, the view draws its own.
    document_frame(&mut state, document_id);
    assert_eq!(
        held(&state),
        [("V(b)".to_owned(), Some((0.5e-3, 1.0e-3)), true, true)]
    );
    // The strip closed inside the view, the view forgets it.
    project_pane_presentation(&mut state.results_parts(), &pane, viewer)
        .expect("the pane projects onto its strip");
    state.results.results.session.xy_strips.clear();
    capture_pane_presentation(&mut state.results_parts(), &pane, viewer);
    assert!(kept(&state).is_empty());
}

/// A host on a run the real controller solved, its first analysis active.
/// A host on the run of `deck`, with every signal it offers ticked.
fn solved_host(deck: &str) -> ResultsTestHost {
    use rspice_app_runs::simulation::controller::test_execution::{
        plot_every_signal, run_manual_batch,
    };
    let run = plot_every_signal(run_manual_batch(deck));
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state
}

fn trace<'a>(model: &'a StripModel, name: &str) -> &'a rspice_results_ui::waves::StripTrace {
    model
        .traces
        .iter()
        .find(|trace| trace.source_waveform_name == name)
        .unwrap_or_else(|| panic!("the strip plots {name}"))
}

/// An NMOS output family, Id against Vds for three gate voltages, from a
/// nested DC sweep: each member's curve is that member's drain current
/// against its own drain voltage, sample for sample, and in saturation it
/// is the level-1 square law.
#[test]
fn a_mosfet_family_plots_each_members_drain_current_against_its_drain_voltage() {
    const KP: f64 = 100.0e-6;
    const W_OVER_L: f64 = 10.0;
    const VTO: f64 = 0.7;
    const LAMBDA: f64 = 0.02;
    let mut state = solved_host(
        "nmos output family\n\
         VD d 0 DC 0\n\
         VG g 0 DC 1\n\
         M1 d g 0 0 nch W=10u L=1u\n\
         .model nch nmos (level=1 vto=0.7 kp=100u lambda=0.02)\n\
         .dc VD 0 3 0.05 VG 1.5 2.5 0.5\n\
         .end\n",
    );
    state.results.results.session.viewer =
        rspice_results::result_presentation::ResultViewer::DcSweep;
    let models = super::lanes::strip(&mut state);
    let model = &models[0];
    let members = [("1.5", 1), ("2", 2), ("2.5", 3)];
    for (vgs, point) in members {
        let suffix = format!(" [VG={vgs}; point {point}]");
        let id = trace(model, &format!("I(VD){suffix}"));
        let vd = trace(model, &format!("V(D){suffix}"));
        let curve = rspice_results_ui::waves::xy::resample(
            (
                vd.x.read_whole().unwrap().as_ref(),
                vd.y.read_whole().unwrap().as_ref(),
            ),
            (
                id.x.read_whole().unwrap().as_ref(),
                id.y.read_whole().unwrap().as_ref(),
            ),
            crate::ui::plot::SampleInterpolation::Linear,
        )
        .expect("one sweep pairs");
        assert!(!curve.interpolated);
        assert_eq!(curve.x.len(), 61, "Vds from 0 to 3 V in 50 mV steps");
        for (k, (&x, &y)) in curve.x.iter().zip(&curve.y).enumerate() {
            assert_eq!(x.to_bits(), vd.y.read_whole().unwrap()[k].to_bits());
            assert_eq!(y.to_bits(), id.y.read_whole().unwrap()[k].to_bits());
            assert!((x - 0.05 * k as f64).abs() < 1.0e-9, "Vds[{k}] = {x}");
        }
        // Saturation at Vds = 3 V: Id = kp/2 · W/L · (Vgs − Vto)² · (1 + λ·Vds).
        let gate: f64 = vgs.parse().unwrap();
        let expected = 0.5 * KP * W_OVER_L * (gate - VTO).powi(2) * (1.0 + LAMBDA * 3.0);
        let solved = curve.y[60].abs();
        assert!(
            (solved - expected).abs() <= 1.0e-6 * expected,
            "Vgs = {gate}: Id(3 V) = {solved}, the square law gives {expected}"
        );
    }

    // The amperes curves plotted against the first member's drain voltage
    // draw one curve per member. Each member's Vds only rises, so the axis
    // says which way it travels and no member carries arrows.
    let colors: Vec<egui::Color32> = members
        .iter()
        .map(|(vgs, point)| trace(model, &format!("I(VD) [VG={vgs}; point {point}]")).color)
        .collect();
    drop(models);
    open_strip(&mut state, "A", signal("V(D) [VG=1.5; point 1]"));
    let ctx = theme_context();
    frame(&ctx, &mut state, Vec::new());
    let shapes = frame(&ctx, &mut state, Vec::new());
    for color in colors {
        assert!(
            arrowheads(&shapes, color).is_empty(),
            "a member drawn along a rising sweep carries no arrows"
        );
    }
    // Every member reads against the drain voltage of its own point, so the
    // strip names the quantity alone, never the column it was chosen from.
    let painted = painted_texts(&ctx, &mut state);
    assert!(
        painted.iter().any(|(text, _)| text == "vs V(D)"),
        "the strip header reads \"vs V(D)\": {painted:?}"
    );
    let caption = painted
        .iter()
        .find(|(text, _)| text == "V(D) \u{b7} V")
        .map(|(_, rect)| *rect)
        .unwrap_or_else(|| panic!("the ruler's caption reads \"V(D) \u{b7} V\": {painted:?}"));
    assert!(
        !painted.iter().any(|(text, _)| text.starts_with("vs V(D) [")
            || text.starts_with("V(D) [VG=1.5; point 1] \u{b7}")),
        "neither names the member column it was chosen from: {painted:?}"
    );
    // How the curves were paired is the ruler's tooltip: at each sample of
    // the sweep of VD.
    ctx.all_styles_mut(|style| {
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    let band = caption.center() + egui::vec2(300.0, 0.0);
    frame(&ctx, &mut state, vec![egui::Event::PointerMoved(band)]);
    let painted = painted_texts(&ctx, &mut state);
    assert!(
        painted
            .iter()
            .any(|(text, _)| text.starts_with("V(D) \u{b7} at each VD sample")),
        "the ruler's tooltip says how the curves were paired: {painted:?}"
    );
}

/// Vout against Vin from a slow transient ramp through a resistor into a
/// diode is the circuit's DC transfer curve: at every DC sweep point inside
/// the ramp the two agree within the transient's tolerance, reltol · |V| +
/// vntol.
#[test]
fn a_transient_ramp_drawn_against_its_input_is_the_dc_transfer_curve() {
    let circuit = "VIN in 0 PWL(0 0 1m 2)\n\
                   R1 in out 1k\n\
                   D1 out 0 dmod\n\
                   .model dmod d (is=1e-14 n=1)\n";
    let mut transient = solved_host(&format!("diode transfer\n{circuit}.tran 1u 1m\n.end\n"));
    let dc = solved_host(&format!(
        "diode transfer\n{}.dc VIN 0 2 0.01\n.end\n",
        circuit.replace("PWL(0 0 1m 2)", "DC 0")
    ));
    let dc_run = &dc.model.simulation.retained.runs[0].analyses[0];
    let dc_out = dc_run
        .waveforms
        .iter()
        .find(|waveform| waveform.name == "V(OUT)")
        .expect("the sweep keeps V(OUT)");
    let models = super::lanes::strip(&mut transient);
    // The transient names its node columns bare; the DC sweep wraps them.
    let vin = trace(&models[0], "IN");
    let vout = trace(&models[0], "OUT");
    let curve = rspice_results_ui::waves::xy::resample(
        (
            vin.x.read_whole().unwrap().as_ref(),
            vin.y.read_whole().unwrap().as_ref(),
        ),
        (
            vout.x.read_whole().unwrap().as_ref(),
            vout.y.read_whole().unwrap().as_ref(),
        ),
        crate::ui::plot::SampleInterpolation::Linear,
    )
    .expect("one transient grid pairs");
    let mut compared = 0;
    for (&v_in, &v_out) in dc_out
        .x
        .read_whole()
        .unwrap()
        .iter()
        .zip(dc_out.y.read_whole().unwrap().iter())
    {
        if !(0.05..=1.95).contains(&v_in) {
            continue;
        }
        let drawn = rspice_results::sampling::sample_at_with(
            &curve.x,
            &curve.y,
            v_in,
            crate::ui::plot::SampleInterpolation::Linear,
        );
        let tolerance = 1.0e-3 * v_out.abs() + 1.0e-6;
        assert!(
            (drawn - v_out).abs() <= tolerance,
            "at Vin = {v_in}: the transient draws {drawn}, the DC sweep {v_out}"
        );
        compared += 1;
    }
    assert!(compared >= 180, "{compared} sweep points compared");

    // Drawn, the curve carries no arrows: Vin only rises along the ramp, so
    // the axis already says which way the transient travels.
    let color = vout.color;
    drop(models);
    open_strip(&mut transient, "V", signal("IN"));
    let ctx = theme_context();
    frame(&ctx, &mut transient, Vec::new());
    assert!(arrowheads(&frame(&ctx, &mut transient, Vec::new()), color).is_empty());
}
