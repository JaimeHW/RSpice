use super::*;
use rspice_results::sweep_table::{SweptAxis, SweptValue};

fn table() -> SweepTable {
    let numbers = |values: &[f64]| {
        values
            .iter()
            .map(|value| SweptValue::Number(*value))
            .collect()
    };
    SweepTable {
        rows: vec!["corner=tt, r=1k".into(), "corner=ff, r=2k".into()],
        analyses: vec![0, 1],
        axes: vec![
            SweptAxis {
                name: "corner".into(),
                unit: String::new(),
                values: vec![SweptValue::Text("tt".into()), SweptValue::Text("ff".into())],
            },
            SweptAxis {
                name: "r".into(),
                unit: String::new(),
                values: numbers(&[1e3, 2e3]),
            },
        ],
        outputs: vec![
            SweepOutput {
                name: "V(out)".into(),
                unit: "V".into(),
                kind: OutputKind::Signal,
                plotted: true,
                values: Vec::new(),
            },
            SweepOutput {
                name: "gain".into(),
                unit: String::new(),
                kind: OutputKind::Measurement,
                plotted: true,
                values: vec![Some(0.5), Some(1.0 / 3.0)],
            },
        ],
        signal_axis: Some(("time".into(), "s".into())),
    }
}

/// With nothing chosen, the sheet draws the first `.MEAS` result against
/// the first quantity that is a number; a corner's name is no X axis.
#[test]
fn the_sheet_opens_on_a_measurement_against_a_numeric_quantity() {
    let table = table();
    assert_eq!(
        resolve(&table, &SweepSheetState::default()),
        (Some(1), Some(1))
    );
    let chosen = SweepSheetState {
        output: Some("V(out)".into()),
        x: Some("corner".into()),
        ..Default::default()
    };
    assert_eq!(resolve(&table, &chosen), (Some(0), Some(1)));
    // A choice the table no longer holds falls back rather than vanishing.
    let gone = SweepSheetState {
        output: Some("bandwidth".into()),
        x: Some("c".into()),
        ..Default::default()
    };
    assert_eq!(resolve(&table, &gone), (Some(1), Some(1)));
}

/// Without a measurement the sheet opens on a voltage: the first the run
/// plots, as the deck names it, or else the first there is, and on a
/// source's current only where no voltage was kept.
#[test]
fn the_sheet_opens_on_a_voltage_before_a_sources_current() {
    let output = |name: &str, unit: &str, plotted| SweepOutput {
        name: name.into(),
        unit: unit.into(),
        kind: OutputKind::Sample,
        plotted,
        values: vec![Some(1.0), Some(2.0)],
    };
    let opens_on = |outputs: Vec<SweepOutput>| {
        let table = SweepTable { outputs, ..table() };
        let (output, _) = resolve(&table, &SweepSheetState::default());
        output.map(|output| table.outputs[output].name.clone())
    };
    let kept = |named: &str| {
        [("I(V1)", "A"), ("V(IN)", "V"), ("V(OUT)", "V")]
            .map(|(name, unit)| output(name, unit, name == named))
            .to_vec()
    };
    assert_eq!(opens_on(kept("V(OUT)")).as_deref(), Some("V(OUT)"));
    assert_eq!(opens_on(kept("")).as_deref(), Some("V(IN)"));
    assert_eq!(opens_on(kept("I(V1)")).as_deref(), Some("V(IN)"));
    let current = vec![output("I(V1)", "A", false)];
    assert_eq!(opens_on(current).as_deref(), Some("I(V1)"));
}

/// A signal's column says where each point read it.
#[test]
fn a_signal_column_names_where_it_was_read() {
    let table = table();
    assert_eq!(output_head(&table, 0, None), "V(out) at end");
    assert_eq!(output_head(&table, 0, Some(5e-3)), "V(out) at 5 ms");
    assert_eq!(output_head(&table, 1, Some(5e-3)), "gain");
}

/// A printed sweep is the sheet's own plot, a line with a dot at every point
/// measured for each level of the quantity off X, and its table of points.
#[test]
fn a_printed_sweep_is_the_sheets_plot_and_its_points() {
    let table = table();
    let state = SweepSheetState::default();
    let values = &table.outputs[1].values;
    let points = SweepPoints {
        table: &table,
        values,
        state: &state,
        significant_digits: 4,
    };
    let inks = [egui::Color32::RED, egui::Color32::BLUE];
    let strip = drawn_strip(&points, PlotView::default(), 7, &inks).expect("a plot");
    assert_eq!(strip.analysis_id, 7);
    assert_eq!(strip.title, "gain against r");
    assert_eq!(strip.abscissa.quantity, "r");
    let looks: Vec<_> = strip
        .curves()
        .map(|curve| (curve.label.as_str(), curve.ink, curve.join))
        .collect();
    let (red, blue) = ([255, 0, 0], [0, 0, 255]);
    assert_eq!(
        looks,
        [
            ("tt", red, DrawnJoin::Line),
            ("tt", red, DrawnJoin::Points),
            ("ff", blue, DrawnJoin::Line),
            ("ff", blue, DrawnJoin::Points),
        ]
    );
    let measured = [0.5, 0.5, 1.0 / 3.0, 1.0 / 3.0];
    for (curve, value) in strip.curves().zip(measured) {
        assert!(curve.y == vec![value], "{}", curve.label);
    }
    let (heads, rows) = printed(&points);
    assert_eq!(heads, ["corner", "r", "gain"]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1][0], "ff");
    assert_eq!(rows[1][2], "0.3333");
}

/// A swept number right-aligns in its column with its scale suffix in a
/// slot as wide as the widest, so in mono the digits of `500`, `2k` and
/// `1Meg` end in one column; a resistor's ohms follow the slot, and a unit
/// that takes no prefix, a temperature, has none.
#[test]
fn a_swept_numbers_digits_end_in_one_column() {
    let axis = |unit: &str, values: &[f64]| SweptAxis {
        name: "r".into(),
        unit: unit.into(),
        values: values
            .iter()
            .map(|value| SweptValue::Number(*value))
            .collect(),
    };
    // What follows the last digit: right-aligned in mono, rows whose
    // digits are followed by one width end their digits in one column.
    let after_digits = |cell: &String| {
        cell.chars()
            .rev()
            .take_while(|c| !c.is_ascii_digit())
            .count()
    };
    let r = slotted_spellings(&axis("", &[500.0, 2e3, 1e6]));
    assert_eq!(r, ["500   ", "2k  ", "1Meg"]);
    assert!(r.iter().all(|cell| after_digits(cell) == 3), "{r:?}");
    assert_eq!(
        slotted_spellings(&axis("Ω", &[500.0, 2e3])),
        ["500 Ω", "2kΩ"]
    );
    let temperatures = axis("°C", &[-40.0, 125.0]);
    assert_eq!(
        slotted_spellings(&temperatures),
        [temperatures.spelled(0), temperatures.spelled(1)]
    );
}

/// A sweep of `count` points over `r`, each measuring the gain of a divider
/// whose lower leg is 1 kΩ.
fn stepped(count: usize) -> SweepTable {
    let r = |row: usize| 1e3 * (row + 1) as f64;
    SweepTable {
        rows: (0..count).map(|row| format!("r={}k", row + 1)).collect(),
        analyses: vec![0; count],
        axes: vec![SweptAxis {
            name: "r".into(),
            unit: String::new(),
            values: (0..count).map(|row| SweptValue::Number(r(row))).collect(),
        }],
        outputs: vec![SweepOutput {
            name: "gain".into(),
            unit: String::new(),
            kind: OutputKind::Measurement,
            plotted: true,
            values: (0..count).map(|row| Some(1e3 / (r(row) + 1e3))).collect(),
        }],
        signal_axis: None,
    }
}

/// An analysis of a run of its own.
fn analysis_key() -> AnalysisPresentationKey {
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::waveform::RetainedWaveform;
    let analysis = AnalysisResult::<RetainedWaveform>::new(
        1,
        rspice_results::analysis_type::AnalysisType::Parametric,
        "Sweep",
        0.0,
    );
    AnalysisPresentationKey::new(rspice_vocabulary::product::DatasetId::new(), &analysis)
}

/// One frame of `draw` over a view of `table`, with the point in row
/// `selected` marked and its row yet to be brought into view.
fn frame<T>(
    ctx: &egui::Context,
    (table, selected): (&SweepTable, Option<usize>),
    size: egui::Vec2,
    events: Vec<egui::Event>,
    draw: impl Fn(&mut Ui, SweepView<'_>) -> T,
) -> (T, egui::FullOutput) {
    use rspice_ui_kit::raster::HeadlessContext as _;
    let analysis = analysis_key();
    let state = SweepSheetState {
        selected: selected.map(|row| SelectedPoint {
            analysis,
            row,
            reveal: true,
        }),
        ..Default::default()
    };
    let mut drawn = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        events,
        ..Default::default()
    };
    let output = ctx.run_headless(input, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            let view = SweepView {
                table,
                values: &table.outputs[0].values,
                state: &state,
                selected,
                plot_view: PlotView::default(),
                result: ResultIdentity::new(analysis, 0),
                significant_digits: 4,
                kind_tag: "DCS",
            };
            drawn = Some(draw(ui, view));
        });
    });
    (drawn.expect("the frame drew"), output)
}

fn plotted(ui: &mut Ui, view: SweepView<'_>) -> SweepResponse {
    show(ui, Some(view), &mut plot::DecimationCache::default())
}

fn context(theme: rspice_ui_kit::Theme) -> egui::Context {
    let ctx = egui::Context::default();
    theme.apply(&ctx);
    ctx.enable_accesskit();
    ctx
}

/// Every circle and every run of words the frame painted.
fn painted(
    output: &egui::FullOutput,
) -> (Vec<egui::epaint::CircleShape>, Vec<(String, egui::Pos2)>) {
    fn walk(
        shape: &egui::Shape,
        circles: &mut Vec<egui::epaint::CircleShape>,
        words: &mut Vec<(String, egui::Pos2)>,
    ) {
        match shape {
            egui::Shape::Circle(circle) => circles.push(*circle),
            egui::Shape::Text(text) => words.push((text.galley.text().to_owned(), text.pos)),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, circles, words)),
            _ => {}
        }
    }
    let (mut circles, mut words) = (Vec::new(), Vec::new());
    for shape in &output.shapes {
        walk(&shape.shape, &mut circles, &mut words);
    }
    (circles, words)
}

fn escape() -> egui::Event {
    egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

/// The radius of a point's dot on the plot.
const DOT_RADIUS: f32 = 4.0 * 0.9;

/// The selected point has two rings round its own dot, at any size of the
/// sheet and in either mode, so a reader who sees no colour finds it; the
/// header and the screen reader name it. With none selected there is no ring.
#[test]
fn a_selected_point_is_ringed_and_named() {
    use rspice_ui_kit::EngineeringCanvasTheme as Canvas;
    use rspice_ui_kit::tokens::Mode;
    let table = stepped(3);
    for (mode, canvas_theme) in [(Mode::Dark, Canvas::Dark), (Mode::Light, Canvas::Light)] {
        for size in [egui::vec2(900.0, 600.0), egui::vec2(480.0, 360.0)] {
            let theme = rspice_ui_kit::Theme {
                mode,
                canvas_theme,
                ..Default::default()
            };
            let drawn = |selected| {
                let ctx = context(theme);
                let once = || frame(&ctx, (&table, selected), size, Vec::new(), plotted).1;
                let _ = once();
                once()
            };
            let ring = |circle: &&egui::epaint::CircleShape| {
                circle.fill == egui::Color32::TRANSPARENT && RINGS.contains(&circle.radius)
            };
            let (circles, words) = painted(&drawn(None));
            assert_eq!(circles.iter().filter(ring).count(), 0);
            assert!(!words.iter().any(|(words, _)| words.contains("selected")));

            let output = drawn(Some(1));
            let (circles, words) = painted(&output);
            let rings: Vec<_> = circles.iter().filter(ring).collect();
            assert_eq!(rings.len(), 2, "{mode:?} {size:?}");
            // The dots stand in the points' order, the selected one between
            // the other two.
            let mut dots: Vec<egui::Pos2> = circles
                .iter()
                .filter(|circle| circle.radius == DOT_RADIUS)
                .map(|circle| circle.center)
                .collect();
            dots.sort_by(|a, b| a.x.total_cmp(&b.x));
            assert_eq!(dots.len(), 3);
            for ring in rings {
                assert!(ring.center.distance(dots[1]) < 0.5, "{ring:?} {dots:?}");
            }
            assert!(
                words
                    .iter()
                    .any(|(words, _)| words.contains("r=2k selected")),
                "{words:?}"
            );
            let told = format!(
                "Selected point: r=2k, gain {}",
                fmt_si_significant(1.0 / 3.0, "", 4)
            );
            let nodes = output
                .platform_output
                .accesskit_update
                .expect("the frame's accessible tree")
                .nodes;
            assert!(
                nodes
                    .iter()
                    .filter_map(|(_, node)| node.label())
                    .any(|label| label.contains(&told)),
                "a screen reader is told the point and its value"
            );
        }
    }
}

/// Escape lets go of the selected point, and says nothing where none is.
#[test]
fn escape_lets_go_of_the_selected_point() {
    let table = stepped(3);
    let size = egui::vec2(900.0, 600.0);
    for (selected, asked) in [
        (Some(1), PointSelection::Cleared),
        (None, PointSelection::Kept),
    ] {
        let ctx = context(rspice_ui_kit::Theme::default());
        let (quiet, _) = frame(&ctx, (&table, selected), size, Vec::new(), plotted);
        assert_eq!(quiet.selection, PointSelection::Kept);
        let (drawn, _) = frame(&ctx, (&table, selected), size, vec![escape()], plotted);
        assert_eq!(drawn.selection, asked);
    }
}

/// The list of the points has the selected one's row in view, and the row the
/// reader picks there is the point selected next.
#[test]
fn the_list_shows_the_selected_row_and_moves_the_selection() {
    let table = stepped(400);
    let size = egui::vec2(600.0, 300.0);
    let ctx = context(rspice_ui_kit::Theme::default());
    let listed = |events| {
        frame(&ctx, (&table, Some(299)), size, events, |ui, view| {
            show_points(ui, &view)
        })
    };
    let _ = listed(Vec::new());
    let (kept, output) = listed(Vec::new());
    assert_eq!(kept, PointSelection::Kept);
    let (_, words) = painted(&output);
    let at = |name: &str| {
        words
            .iter()
            .find(|(words, _)| words.trim() == name)
            .map(|(_, at)| *at)
    };
    assert!(
        at("300k").is_some(),
        "the point's row is in view: {words:?}"
    );
    assert!(at("1k").is_none(), "the list has left its first rows");
    let other = at("299k").expect("the row beside it");
    let edge = |pressed| egui::Event::PointerButton {
        pos: other,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let (_, _) = listed(vec![egui::Event::PointerMoved(other)]);
    let (pressed, _) = listed(vec![edge(true)]);
    let (released, _) = listed(vec![edge(false)]);
    assert!(
        [pressed, released].contains(&PointSelection::Chosen(298)),
        "{pressed:?} {released:?}"
    );
    let (let_go, _) = listed(vec![escape()]);
    assert_eq!(let_go, PointSelection::Cleared);
}
