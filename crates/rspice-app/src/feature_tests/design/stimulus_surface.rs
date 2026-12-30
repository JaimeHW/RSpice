//! The stimulus surface drawn through the design context a whole application
//! lends: what the stage publishes and paints, and its verbs.

use crate::workbench::RSpiceApp;
use egui::{Pos2, Rect, vec2};
use rspice_app_design::workbench::design::DesignFeature;
use rspice_app_design::workbench::design::inspector::stimulus as panel;
use rspice_app_design::workbench::state::stimulus_editor::{NAME_FIELD, POINTS_FIELD};
use rspice_app_design::workbench::surfaces::stimulus::tests::stage_size;
use rspice_app_design::workbench::surfaces::stimulus::*;
use rspice_app_state::state::stimulus_library::definition::StimulusId;
use rspice_app_state::state::stimulus_library::fixtures;
use rspice_app_workbench::workbench::framework::feature::Cx;
use rspice_design::properties::pwl_table::tokens;
use rspice_ui_kit::raster::HeadlessContext as _;

/// An application whose project holds the fixture library.
pub(super) fn seeded(selection: &str) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    app.state.workbench.workspace = rspice_app_state::workbench::workspace::Workspace::Stimulus;
    app.state.design.selected_stimulus_definition = Some(selection.to_owned());
    app
}

/// The id of the fixture stimulus called `name`.
fn held(app: &RSpiceApp, name: &str) -> StimulusId {
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .expect("a fixture stimulus")
        .id()
}

/// Type `text` into `field` of the stimulus called `name`, without leaving
/// the field.
fn type_into(app: &mut RSpiceApp, name: &str, field: &str, text: &str) {
    let id = held(app, name);
    app.state
        .design
        .stimulus_editor
        .set_field_text(id, field, text.to_owned());
}

/// Commit `value` into `field` of the stimulus called `name`, as leaving the
/// field does.
fn commit(app: &mut RSpiceApp, name: &str, field: &str, value: &str) {
    let id = held(app, name);
    rspice_app_design::workbench::app::actions::stimulus::edit_field(
        id,
        &mut app.state.model,
        &mut app.state.workbench,
        field,
        value,
    );
}

/// One of the two places a stimulus is drawn: the page or the right panel.
type Place = fn(&mut egui::Ui, &mut Cx<'_, DesignFeature>);

/// The right panel at its own width, tall enough to show all of it.
const PANEL: egui::Vec2 = vec2(312.0, 1_600.0);

/// Every string the page publishes at one size.
fn published(app: &mut RSpiceApp, size: egui::Vec2) -> Vec<String> {
    published_by(app, size, show)
}

/// Every string the right panel publishes.
fn published_in_panel(app: &mut RSpiceApp) -> Vec<String> {
    published_by(app, PANEL, panel::show)
}

fn published_by(app: &mut RSpiceApp, size: egui::Vec2, place: Place) -> Vec<String> {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| place(ui, &mut app.design_cx()));
        },
    );
    output
        .platform_output
        .accesskit_update
        .expect("AccessKit stage tree")
        .nodes
        .into_iter()
        .flat_map(|(_, node)| {
            [
                node.label().map(str::to_owned),
                node.value().map(str::to_owned),
            ]
        })
        .flatten()
        .collect()
}

/// Every text shape the page painted, with the clip rectangle it landed in.
fn painted(app: &mut RSpiceApp, size: egui::Vec2) -> Vec<(String, Rect, Rect)> {
    painted_by(app, size, show)
}

/// Every text shape the right panel painted, likewise.
fn painted_in_panel(app: &mut RSpiceApp) -> Vec<(String, Rect, Rect)> {
    painted_by(app, PANEL, panel::show)
}

fn painted_by(app: &mut RSpiceApp, size: egui::Vec2, place: Place) -> Vec<(String, Rect, Rect)> {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| place(ui, &mut app.design_cx()));
        },
    );
    let mut lines = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, clipped.clip_rect, &mut lines);
    }
    lines
}

fn collect_text(shape: &egui::epaint::Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
    match shape {
        egui::epaint::Shape::Text(text) => out.push((
            text.galley.job.text.clone(),
            Rect::from_min_size(text.pos, text.galley.size()),
            clip,
        )),
        egui::epaint::Shape::Vec(shapes) => {
            for shape in shapes {
                collect_text(shape, clip, out);
            }
        }
        _ => {}
    }
}

#[test]
fn an_empty_library_offers_the_one_verb_that_resolves_it() {
    let mut app = RSpiceApp::test_instance();
    let published = published(&mut app, vec2(900.0, 470.0));
    assert!(published.contains(&"No stimuli yet".to_owned()));
    assert!(published.contains(&"New stimulus".to_owned()));
}

/// A library with definitions and no selection reads the first one rather
/// than showing an empty centre over a list.
#[test]
fn a_library_with_no_selection_opens_on_its_first_definition() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    let published = published(&mut app, vec2(900.0, 470.0));
    assert_eq!(
        app.state.design.selected_stimulus_definition.as_deref(),
        Some("sensor_diff_1k")
    );
    assert!(published.contains(&"sensor_diff_1k".to_owned()));
}

/// Each band publishes something a reader can find it by.
#[test]
fn every_band_publishes_its_own_strings() {
    let mut app = seeded("sensor_diff_1k");
    let published = published(&mut app, vec2(1000.0, 470.0));
    for expected in [
        // Identity.
        "Name",
        "Type",
        "Quantity",
        "not used",
        "Undo",
        "Redo",
        // Proof.
        "Fit",
        "Transient",
        // Footer. The specification and nothing else: the head of a library
        // record's card is a placeholder instance between placeholder nets,
        // and what the engine says about the record is said at the fields it
        // is about.
        "SIN(0 2m 1k 0 0 0) AC 1m 0",
    ] {
        assert!(
            published.iter().any(|text| text == expected),
            "the stage never published {expected:?}; it published {published:?}"
        );
    }
    assert!(
        !published.iter().any(|text| text.starts_with("Frequency")),
        "the settings are in the right panel, not on the page: {published:?}"
    );
}

/// The right panel with no stimulus to set says so.
#[test]
fn the_panel_of_an_empty_library_says_nothing_is_selected() {
    let mut app = RSpiceApp::test_instance();
    let published = published_in_panel(&mut app);
    assert!(
        published
            .iter()
            .any(|text| text == "No stimulus is selected"),
        "{published:?}"
    );
}

/// A noise stimulus draws one realisation of the train a run draws, says
/// that it is one, and keeps the figures that describe the whole train.
#[test]
fn a_noise_definition_draws_one_realisation() {
    let mut app = seeded("supply_trnoise");
    let published = published(&mut app, vec2(1000.0, 470.0));
    assert!(
        published
            .iter()
            .any(|text| text.starts_with("One random draw")),
        "{published:?}"
    );
    assert!(
        published.iter().any(|text| text.contains("Waveform of")),
        "the plot never announced a waveform: {published:?}"
    );
    assert!(
        !published.iter().any(|text| text.contains("no waveform")),
        "{published:?}"
    );
    assert!(published.iter().any(|text| text.starts_with("white RMS ")));
}

/// The points of the library definition called `name`, as written.
fn written_points(app: &RSpiceApp, name: &str) -> String {
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .expect("the fixture")
        .value
        .clone()
}

/// Drag a point of the open PWL definition on the plot to where `to` puts it,
/// given the drawn points from left to right, and let it go. Returns how many
/// points were drawn.
fn drag_point(app: &mut RSpiceApp, index: usize, to: &dyn Fn(&[Pos2]) -> Pos2) -> usize {
    let size = stage_size(1024.0, 640.0);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let frame = |app: &mut RSpiceApp, events: Vec<egui::Event>| {
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show(ui, &mut app.design_cx()));
            },
        )
    };
    let shown = frame(app, Vec::new());
    // The points are the plot's small rings; nothing else on the stage is.
    let mut rings = shown
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::epaint::Shape::Circle(ring)
                if (ring.radius - 3.0).abs() < 0.01 && (ring.stroke.width - 1.2).abs() < 0.01 =>
            {
                Some(ring.center)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    rings.sort_by(|left, right| left.x.total_cmp(&right.x));
    let Some(&from) = rings.get(index) else {
        return rings.len();
    };
    let to = to(&rings);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let leaving = from + (to - from).normalized() * 14.0;
    frame(app, vec![egui::Event::PointerMoved(from)]);
    frame(app, vec![button(from, true)]);
    frame(app, vec![egui::Event::PointerMoved(leaving)]);
    frame(app, vec![egui::Event::PointerMoved(to)]);
    frame(app, vec![button(to, false)]);
    frame(app, Vec::new());
    rings.len()
}

/// A PWL point dragged on the plot moves to where it is let go, on the grid
/// the plot draws, every other point as written; and one Undo puts it back.
#[test]
fn a_pwl_point_dragged_on_the_plot_moves_and_one_undo_puts_it_back() {
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let mut app = seeded("vdd_ramp_1ms");
    let written = "0 0 1m 5 6m 5";
    assert_eq!(written_points(&app, "vdd_ramp_1ms"), written);

    let drawn = drag_point(&mut app, 1, &|rings| rings[1] + vec2(-80.0, 60.0));
    assert_eq!(drawn, 3, "the three points are not drawn");

    let moved = written_points(&app, "vdd_ramp_1ms");
    let tokens = moved.split_whitespace().collect::<Vec<_>>();
    assert_eq!(tokens.len(), 6, "{moved}");
    assert_eq!(
        (tokens[0], tokens[1], tokens[4], tokens[5]),
        ("0", "0", "6m", "5"),
        "the points not dragged were rewritten: {moved}"
    );
    let time = rspice_app_state::quantity::parse_engineering_value(tokens[2]).expect("a time");
    let value = rspice_app_state::quantity::parse_engineering_value(tokens[3]).expect("a level");
    assert!(
        time < 1e-3 && value < 5.0,
        "the point did not move left and down: {moved}"
    );

    app.state.workbench.workspace = Workspace::Stimulus;
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        written_points(&app, "vdd_ramp_1ms"),
        written,
        "one Undo did not put the point back"
    );
}

/// A point pulled straight up keeps its time as written, however fine it is
/// beside the grid; one pulled sideways keeps its level. A table separated by
/// commas offers its points too, and a cell that holds a design variable
/// keeps it.
#[test]
fn a_dragged_point_rewrites_only_the_coordinate_that_moved() {
    for (table, index, by, moved) in [
        ("0 0 1m 0 1.0001m 3.3 2m 3.3", 2, vec2(6.0, 60.0), 5),
        ("0,0 1m,5.0001 6m,5", 1, vec2(-90.0, 6.0), 2),
        ("0 0 {0.5m+0.5m} 5 6m 5", 1, vec2(-90.0, 60.0), 3),
    ] {
        let mut app = seeded("vdd_ramp_1ms");
        commit(&mut app, "vdd_ramp_1ms", POINTS_FIELD, table);
        let before = tokens(&written_points(&app, "vdd_ramp_1ms"));
        let drawn = drag_point(&mut app, index, &|rings| rings[index] + by);
        assert_eq!(drawn, before.len() / 2, "{table}: not every point is drawn");
        let after = tokens(&written_points(&app, "vdd_ramp_1ms"));
        let changed = (0..before.len())
            .filter(|cell| before[*cell] != after[*cell])
            .collect::<Vec<_>>();
        assert_eq!(changed, [moved], "{table}: {before:?} became {after:?}");
    }
}

/// A drag in a window zoomed in on a fast edge writes the digits that window
/// tells apart.
#[test]
fn a_point_dragged_in_a_fine_window_is_written_as_finely() {
    use rspice_app_design::workbench::state::stimulus_editor::PreviewSpan;

    let mut app = seeded("vdd_ramp_1ms");
    commit(&mut app, "vdd_ramp_1ms", POINTS_FIELD, "0 0 1m 5 6m 5");
    app.state.design.stimulus_editor.span = PreviewSpan::Window {
        start: 0.999e-3,
        stop: 1.001e-3,
    };
    assert_eq!(
        drag_point(&mut app, 0, &|rings| rings[0] + vec2(60.0, 0.0)),
        1,
        "only the middle point is in the window"
    );
    let moved = tokens(&written_points(&app, "vdd_ramp_1ms"));
    let time = rspice_app_state::quantity::parse_engineering_value(&moved[2]).expect("a time");
    assert!(
        time > 1.00001e-3 && time < 1.0005e-3,
        "the point is not where it was let go: {moved:?}"
    );
}

/// A PWL point let go past a neighbour stops on the neighbour's time, a step,
/// so a drag never writes a table whose times run backwards, which every run
/// refuses.
#[test]
fn a_pwl_point_dragged_past_a_neighbour_stops_at_its_time() {
    let times = |app: &RSpiceApp| {
        written_points(app, "vdd_ramp_1ms")
            .split_whitespace()
            .step_by(2)
            .map(|token| {
                rspice_app_state::quantity::parse_engineering_value(token).expect("a time")
            })
            .collect::<Vec<_>>()
    };
    let same = |found: &[f64], expected: [f64; 3]| {
        found.len() == expected.len()
            && found.iter().zip(expected).all(|(found, expected)| {
                (found - expected).abs() <= 1e-9 * expected.abs().max(1e-3)
            })
    };

    // The middle point, let go far past the last.
    let mut app = seeded("vdd_ramp_1ms");
    assert_eq!(
        drag_point(&mut app, 1, &|rings| rings[2] + vec2(300.0, 0.0)),
        3
    );
    let found = times(&app);
    assert!(same(&found, [0.0, 6e-3, 6e-3]), "{found:?}");

    // The last point, let go before the first.
    let mut app = seeded("vdd_ramp_1ms");
    assert_eq!(
        drag_point(&mut app, 2, &|rings| rings[0] + vec2(-100.0, 0.0)),
        3
    );
    let found = times(&app);
    assert!(same(&found, [0.0, 1e-3, 1e-3]), "{found:?}");
}

/// A field reading a parameter that a SPICE directive note on the design
/// defines is drawn at the value the run's deck gives it, not refused as a
/// name the test does not define: the note's `.param` is a card of the deck.
#[test]
fn a_stimulus_reading_a_note_parameter_draws_with_the_decks_value() {
    use rspice_app_state::state::{DesignNote, DesignNoteKind};

    let mut app = seeded("bridge_cal_step");
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes
        .push(
            DesignNote::new(
                7_002,
                rspice_app_state::state::Point::new(40, 300),
                DesignNoteKind::SpiceDirective,
                ".param amp=2m\n.param swing={amp*2}",
            )
            .expect("a directive note"),
        );
    app.state.sync_active_schematic_to_workspace();
    commit(&mut app, "bridge_cal_step", "v2", "{swing}");

    let stage = resolve(&mut app.design_cx()).expect("stage");
    let realization = &stage.realization;
    assert_eq!(realization.defect, None, "{:?}", realization.variables);
    let swing = realization
        .variables
        .iter()
        .find(|variable| variable.name.eq_ignore_ascii_case("swing"))
        .map(|variable| variable.value);
    assert!(
        swing.is_some_and(|value| (value - 4e-3).abs() < 1e-12),
        "{:?}",
        realization.variables
    );
}

/// A field holding a design variable is drawn at the active test's value, and
/// the strip says which value it used.
#[test]
fn a_stimulus_reading_a_variable_draws_with_the_test_value_and_lists_it() {
    use rspice_app_state::state::{DesignVariable, DesignVariableQuantity};

    let mut app = seeded("bridge_cal_step");
    app.state.open_project_session();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance has a stable plan")
        .id();
    let variable = DesignVariable::new(
        "VDD",
        "3.3",
        DesignVariableQuantity::Dimensionless,
        "supply",
        None,
        false,
    )
    .expect("valid design variable");
    app.state
        .model
        .workspace
        .content
        .add_design_variable(plan, variable)
        .expect("the test accepts it");
    commit(&mut app, "bridge_cal_step", "v2", "{vdd}");

    let published = published(&mut app, vec2(1000.0, 470.0));
    assert!(
        published.iter().any(|text| text == "VDD = 3.3"),
        "the strip never said which value it used: {published:?}"
    );
    assert!(
        published.iter().any(|text| text == "\u{394} 3.31 V"),
        "the step is not drawn to the test's 3.3 V: {published:?}"
    );
    assert!(
        !published.iter().any(|text| text.contains("not defined")),
        "{published:?}"
    );
}

/// A waveform centred on zero states zero, not the rounding two float steps
/// leave behind.
///
/// The midpoint tick of a symmetric range is `minimum + (maximum - minimum) /
/// 2`, which for an AM carrier about 0 V came out as `-6.938893903907228e-16`
/// — below the engineering ladder's last decade, so the formatter fell back to
/// a bare exponent, and a label that long was painted off the left of the
/// stage. Both halves are pinned here: the value snaps to zero, and every tick
/// label is short enough to be a tick label.
#[test]
fn a_waveform_centred_on_zero_states_zero_on_its_axis() {
    let mut app = seeded("emi_am_150k");
    let size = stage_size(1024.0, 640.0);
    // Axis ticks are painted, not announced, so they are read off the frame's
    // own text shapes rather than out of the accessibility tree.
    let painted = painted(&mut app, size);
    let texts = painted
        .iter()
        .map(|(text, ..)| text.as_str())
        .collect::<Vec<_>>();
    assert!(
        texts.contains(&"0"),
        "the axis never stated zero: {texts:?}"
    );
    for (text, rect, _) in &painted {
        assert!(
            !text.contains("e-1") && !text.contains("e-0"),
            "a tick fell off the engineering ladder: {text:?}"
        );
        assert!(
            rect.left() >= -0.5,
            "{text:?} is painted left of the stage at {rect:?}"
        );
    }
}

/// A window holding five hundred cycles says so where the reader is looking,
/// and the plot announces itself as a band rather than as a waveform. A window
/// that carries its shape says nothing, because there is nothing to warn about.
#[test]
fn a_many_cycle_window_announces_its_band_and_a_curve_does_not() {
    let mut app = many_cycle_train();
    let band = published(&mut app, stage_size(1024.0, 640.0));
    assert!(
        band.iter().any(|text| text == "500 cycles \u{b7} envelope"),
        "the strip never stated what it is drawing: {band:?}"
    );
    assert!(
        band.iter()
            .any(|text| text.contains("Waveform of")
                && text.contains("500 cycles \u{b7} envelope")),
        "the plot announced itself as a waveform: {band:?}"
    );

    let mut app = seeded("sensor_diff_1k");
    let curve = published(&mut app, stage_size(1024.0, 640.0));
    assert!(
        !curve.iter().any(|text| text.contains("envelope")),
        "a curve called itself a band: {curve:?}"
    );
}

/// A pulse train with five hundred cycles in the plan's transient window, which
/// is the shape a uniform grid cannot draw.
fn many_cycle_train() -> RSpiceApp {
    let mut app = seeded("bridge_cal_step");
    for (field, value) in [("tr", "1n"), ("tf", "1n"), ("pw", "1u"), ("per", "2u")] {
        commit(&mut app, "bridge_cal_step", field, value);
    }
    app.state.design.stimulus_editor.span =
        rspice_app_design::workbench::state::stimulus_editor::PreviewSpan::Transient;
    app
}

/// A finding reaches the field its rule named, and no other.
///
/// The fixture's advisory is `Before TD the output holds V1, not 0`, which is
/// about TD and names V1. Both are fields of a pulse's sheet, so a surface
/// that looked for a field's label inside the sentence — which this one did —
/// marked V1 as well, and would have marked neither had the sheet spelled the
/// label `Delay`. The contract has always stated the field; this asserts it is
/// what the instrument reads.
#[test]
fn a_finding_lands_on_the_field_its_rule_named() {
    let mut app = seeded("bridge_cal_step");
    let stage = resolve(&mut app.design_cx()).expect("stage");
    let about_td = stage
        .field_findings("td")
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    assert!(
        about_td.iter().any(|message| message.contains("Before TD")),
        "TD carries its own advisory: {:?}",
        stage.findings
    );
    assert_eq!(
        stage.field_findings("v1").count(),
        0,
        "the field a message merely names is not the field it is about: {:?}",
        stage.findings
    );
}

/// A name the library already holds is stated at the name while it is typed,
/// in words under the field rather than only in a hover.
#[test]
fn a_name_collision_is_stated_under_the_name_field() {
    let mut app = seeded("bridge_cal_step");
    type_into(&mut app, "bridge_cal_step", NAME_FIELD, "sensor_diff_1k");
    let stage = resolve(&mut app.design_cx()).expect("stage");
    let reason = "This project already has a stimulus named 'sensor_diff_1k'. Choose another name.";
    assert!(
        stage
            .field_findings(NAME_FIELD)
            .any(|finding| finding.blocking() && finding.message == reason),
        "{:?}",
        stage.findings
    );
    let published = published(&mut app, vec2(1000.0, 470.0));
    assert!(
        published.iter().any(|text| text.contains(reason)),
        "the reason is on screen: {published:?}"
    );
}

/// A name with a space in it is not taken when the field is left: it stays
/// in the field as typed, outlined, with the reason and the characters a name
/// may hold under it, and the stimulus keeps the name it had.
#[test]
fn a_name_that_is_not_one_word_stays_in_the_name_field_with_its_reason() {
    use rspice_app_design::workbench::app::actions::stimulus::commit_field;

    let mut app = seeded("bridge_cal_step");
    let id = held(&app, "bridge_cal_step");
    type_into(&mut app, "bridge_cal_step", NAME_FIELD, "rail 3v3");
    let state = &mut app.state;
    commit_field(
        id,
        &mut state.design.selected_stimulus_definition,
        &mut state.design.stimulus_editor,
        &mut state.model,
        &mut state.workbench,
        (NAME_FIELD, "rail 3v3"),
    );
    assert_eq!(held(&app, "bridge_cal_step"), id, "the name is kept");
    assert_eq!(
        app.state.design.stimulus_editor.field_text(id, NAME_FIELD),
        Some("rail 3v3"),
        "what was typed stays in the field"
    );
    let stage = resolve(&mut app.design_cx()).expect("stage");
    let reason = "'rail 3v3' cannot be a stimulus name. A name is one word that starts with a \
                  letter or _ and holds only letters, digits and the characters _ . # : %.";
    assert!(
        stage
            .field_findings(NAME_FIELD)
            .any(|finding| finding.blocking() && finding.message == reason),
        "{:?}",
        stage.findings
    );
    let painted = painted(&mut app, vec2(1000.0, 600.0));
    let name = painted
        .iter()
        .find(|(text, ..)| text == "rail 3v3")
        .expect("the typed name is drawn");
    let under = painted
        .iter()
        .find(|(text, ..)| text == reason)
        .expect("the reason is drawn");
    assert!(
        under.1.top() >= name.1.bottom() && under.1.intersects(under.2),
        "the reason stands under the name, on screen: {name:?} {under:?}"
    );
}

/// Text a numeric field cannot read is not written: it stays in the field,
/// the reason stands under the field, and the stimulus keeps its value.
#[test]
fn an_unreadable_rise_time_stays_in_its_field_with_the_reason_under_it() {
    use rspice_app_design::workbench::app::actions::stimulus::commit_field;
    use rspice_app_design::workbench::state::stimulus_editor::read_field;

    let mut app = seeded("bridge_cal_step");
    let id = held(&app, "bridge_cal_step");
    type_into(&mut app, "bridge_cal_step", "tr", "1nn");
    let state = &mut app.state;
    commit_field(
        id,
        &mut state.design.selected_stimulus_definition,
        &mut state.design.stimulus_editor,
        &mut state.model,
        &mut state.workbench,
        ("tr", "1nn"),
    );
    let record = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .get(id)
        .expect("held");
    assert_eq!(
        read_field(record, "tr"),
        "1u",
        "the stimulus keeps its rise time"
    );
    assert_eq!(
        app.state.design.stimulus_editor.field_text(id, "tr"),
        Some("1nn"),
        "what was typed stays in the field"
    );
    let stage = resolve(&mut app.design_cx()).expect("stage");
    let reason = "'1nn' is not a number. Write digits with at most one scale letter after \
                  them, such as 1.5, 2u or 2us.";
    assert!(
        stage
            .field_findings("tr")
            .any(|finding| finding.blocking() && finding.message == reason),
        "{:?}",
        stage.findings
    );
    let painted = painted_in_panel(&mut app);
    let label = painted
        .iter()
        .find(|(text, ..)| text.starts_with("Rise time"))
        .expect("the rise time's label is drawn");
    let typed = painted
        .iter()
        .find(|(text, ..)| text == "1nn")
        .expect("what was typed is drawn");
    let under = painted
        .iter()
        .find(|(text, ..)| text == reason)
        .expect("the reason is drawn");
    assert!(
        under.1.top() >= typed.1.bottom()
            && under.1.top() >= label.1.bottom()
            && (label.1.left()..=typed.1.left()).contains(&under.1.left())
            && under.1.intersects(under.2),
        "the reason stands under the rise time's field, on screen: {label:?} {typed:?} \
         {under:?}"
    );
}

/// A refused field is the one reason the plot gives: a register length of
/// 7.5 is stated under its field and in the curve's place, and what the
/// engine then says of the card it leaves is not said beside it.
#[test]
fn a_refused_field_is_the_one_reason_the_plot_gives() {
    use rspice_app_state::state::ComponentType;
    use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;

    let mut app = seeded("link_prbs7");
    let mut prbs = StimulusDefinition::new("link_prbs7", ComponentType::VoltageSourcePrbs)
        .expect("a PRBS source is placeable");
    prbs.value = "0".to_owned();
    prbs.params = "vhigh=800m rate=10G seed=1 length=7".to_owned();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(prbs)
        .expect("a unique name");
    commit(&mut app, "link_prbs7", "length", "7.5");
    let stage = resolve(&mut app.design_cx()).expect("stage");
    let refusal = stage
        .realization
        .defect
        .clone()
        .expect("the engine refuses the card");
    let reason = stage
        .field_findings("length")
        .find(|finding| finding.blocking())
        .map(|finding| finding.message.clone())
        .expect("the length is refused under its field");
    assert_ne!(refusal, reason, "the engine's refusal is a knock-on");
    for (place, painted) in [
        ("the curve's place", painted(&mut app, vec2(1130.0, 900.0))),
        ("the panel", painted_in_panel(&mut app)),
    ] {
        let said = |text: &str| painted.iter().filter(|(line, ..)| line == text).count();
        assert_eq!(said(&reason), 1, "{place} gives the reason: {painted:?}");
        assert_eq!(said(&refusal), 0, "{place}: {painted:?}");
    }
}

/// A point list from a file, with no file chosen yet, is one problem: it is
/// said at the field and in the curve's place, and the netlister's refusal of
/// the same line is not a second one.
#[test]
fn a_file_list_without_a_file_is_one_problem() {
    use rspice_app_state::state::stimulus_library::definition::{StimulusFamily, StimulusKind};

    let mut app = seeded("bridge_cal_step");
    let name = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .new_definition(StimulusFamily::PwlFile, StimulusKind::Voltage)
        .expect("a file list is placeable")
        .name()
        .to_owned();
    app.state.design.selected_stimulus_definition = Some(name);
    let stage = resolve(&mut app.design_cx()).expect("stage");
    assert_eq!(stage.errors(), 1, "{:?}", stage.findings);
    for (place, painted) in [
        ("the centre", painted(&mut app, vec2(1130.0, 900.0))),
        ("the panel", painted_in_panel(&mut app)),
    ] {
        let said = |text: &str| {
            painted
                .iter()
                .filter(|(line, ..)| line.contains(text))
                .count()
        };
        assert_eq!(said("No data file is chosen."), 1, "{place}: {painted:?}");
        assert_eq!(said("no data file selected"), 0, "{place}: {painted:?}");
    }
}

/// A pulse whose only remark is its delay states it as a note, behind a mark,
/// and nothing about it is a warning.
#[test]
fn a_pulse_with_only_a_delay_shows_a_note_and_no_warning() {
    let mut app = seeded("bridge_cal_step");
    let stage = resolve(&mut app.design_cx()).expect("stage");
    assert!(
        stage
            .findings
            .iter()
            .all(|finding| finding.severity == Severity::Note),
        "{:?}",
        stage.findings
    );
    assert!(
        stage
            .field_findings("td")
            .any(|finding| finding.message == "Before TD the output holds V1."),
        "{:?}",
        stage.findings
    );
    let published = published_in_panel(&mut app);
    assert!(
        published
            .iter()
            .any(|text| text == "Note: Before TD the output holds V1."),
        "{published:?}"
    );
    assert!(
        !published.iter().any(|text| text.starts_with("Warning:")),
        "{published:?}"
    );
}

/// A current stimulus names its levels in current words.
#[test]
fn a_current_fm_stimulus_reads_its_amplitude_as_a_current() {
    use rspice_app_state::state::stimulus_library::definition::StimulusKind;

    let mut app = seeded("fm_interferer_100k");
    let id = held(&app, "fm_interferer_100k");
    let library = &mut app.state.model.workspace.content.stimulus_library;
    let current = library
        .get(id)
        .expect("held")
        .with_kind(StimulusKind::Current);
    *library.get_mut(id).expect("held") = current;
    let published = published_in_panel(&mut app);
    for label in ["Offset (IO)", "Amplitude (IA)"] {
        assert!(
            published.iter().any(|text| text.starts_with(label)),
            "{label}: {published:?}"
        );
    }
    assert!(
        !published.iter().any(|text| text.contains("(VA)")),
        "{published:?}"
    );
    let painted = painted(&mut app, vec2(1600.0, 700.0));
    assert!(
        painted.iter().any(|(text, ..)| text == "Current"),
        "the quantity reads as a word: {painted:?}"
    );
}

/// The footer states the specification, without the card head a library
/// record has no instance or nets to fill.
#[test]
fn the_footer_states_a_specification_rather_than_a_card() {
    let mut app = seeded("bridge_cal_step");
    let stage = resolve(&mut app.design_cx()).expect("stage");
    assert_eq!(
        stage.spec.as_deref(),
        Ok("PULSE(-10m 10m 100u 1u 1u 500u 1m)"),
        "{:?}",
        stage.spec
    );
}

/// A name the library already holds is refused when it is committed, the
/// stimulus keeps its name and a notice says why; a free name is taken.
#[test]
fn a_name_the_library_holds_is_refused_when_committed() {
    use rspice_app_design::workbench::app::actions::stimulus::commit_pending_field;

    let mut app = seeded("bridge_cal_step");
    let id = held(&app, "bridge_cal_step");
    type_into(&mut app, "bridge_cal_step", NAME_FIELD, "sensor_diff_1k");
    let stage = resolve(&mut app.design_cx()).expect("stage");
    assert!(stage.errors() > 0);

    let state = &mut app.state;
    commit_pending_field(
        &mut state.design.selected_stimulus_definition,
        &mut state.design.stimulus_editor,
        &mut state.model,
        &mut state.workbench,
    );
    assert_eq!(held(&app, "bridge_cal_step"), id, "the name is kept");
    let notices = app.state.raised_notices();
    assert!(
        matches!(
            notices.as_slice(),
            [(title, why)] if title == "Stimulus not renamed" && why.contains("sensor_diff_1k")
        ),
        "{notices:?}"
    );

    type_into(&mut app, "bridge_cal_step", NAME_FIELD, "bridge_cal_step_2");
    let state = &mut app.state;
    commit_pending_field(
        &mut state.design.selected_stimulus_definition,
        &mut state.design.stimulus_editor,
        &mut state.model,
        &mut state.workbench,
    );
    assert_eq!(held(&app, "bridge_cal_step_2"), id);
    assert_eq!(
        app.state.design.selected_stimulus_definition.as_deref(),
        Some("bridge_cal_step_2"),
        "the selection follows the stimulus it was on"
    );
    let stage = resolve(&mut app.design_cx()).expect("stage");
    assert_eq!(stage.errors(), 0, "{:?}", stage.findings);
}

/// The proof surface is evaluated when something it depends on changes, and
/// not otherwise.
#[test]
fn a_frame_that_changed_nothing_does_not_re_evaluate_the_waveform() {
    let mut app = seeded("sensor_diff_1k");
    let size = stage_size(1024.0, 640.0);
    let _ = published(&mut app, size);
    let after_first = app.state.design.stimulus_editor.evaluations();
    let _ = published(&mut app, size);
    assert_eq!(app.state.design.stimulus_editor.evaluations(), after_first);

    commit(&mut app, "sensor_diff_1k", "va", "9m");
    let _ = published(&mut app, size);
    assert_eq!(
        app.state.design.stimulus_editor.evaluations(),
        after_first + 1
    );
}

/// The number a tick label states, read back the way a reader would: the
/// typographic minus the axis draws is a minus.
fn tick_value(text: &str) -> Option<f64> {
    let digits = text.strip_suffix('V').unwrap_or(text);
    rspice_app_state::quantity::parse_engineering_value(
        &digits.replace('\u{b5}', "u").replace('\u{2212}', "-"),
    )
    .ok()
}

/// The value axis of one painted frame: `(value, label)` for every label in
/// the right-aligned column left of the plot.
fn value_axis(painted: &[(String, Rect, Rect)]) -> Vec<(f64, Rect)> {
    let mut columns = std::collections::BTreeMap::<i32, Vec<(f64, Rect)>>::new();
    for (text, rect, _) in painted {
        let Some(value) = tick_value(text) else {
            continue;
        };
        // Labels that end at the same x are one right-aligned column.
        columns
            .entry((rect.right() * 2.0).round() as i32)
            .or_default()
            .push((value, *rect));
    }
    // An axis states different values at different heights, the larger ones
    // higher; a column of one value repeated, or of values that grow down
    // the screen, is a form's fields, not an axis.
    columns
        .into_values()
        .filter(|ticks| {
            ticks
                .iter()
                .any(|(_, at)| (at.center().y - ticks[0].1.center().y).abs() > 1.0)
        })
        .filter(|ticks| ticks.iter().any(|(value, _)| *value != ticks[0].0))
        .filter(|ticks| {
            ticks.iter().all(|(value, at)| {
                ticks
                    .iter()
                    .all(|(other, other_at)| other <= value || other_at.center().y < at.center().y)
            })
        })
        .max_by_key(Vec::len)
        .unwrap_or_default()
}

/// A value label is drawn at the value it states.
///
/// The first version of the axis labelled the padded ends of the range and let
/// the formatter round them, so a 2 mV sine read `2m` at a line 2.48 mV up and
/// a ramp to 5 V read `-1`, `2`, `6`. Every label is held here to be a number
/// on one straight scale with every other: equal steps in value are equal
/// steps on the screen, which a rounded label at an unrounded position breaks.
/// The scale is taken from the labels inside the axis; a label at either end
/// is centred on its line, or, where its line is the plot's edge, stands on
/// that line from inside, as every Results axis draws its ends.
#[test]
fn every_value_tick_is_drawn_at_the_value_it_states() {
    for name in [
        "sensor_diff_1k",
        "vdd_ramp_1ms",
        "bridge_cal_step",
        "emi_am_150k",
    ] {
        let mut app = seeded(name);
        let painted = painted(&mut app, stage_size(1440.0, 900.0));
        let mut axis = value_axis(&painted);
        axis.sort_by(|left, right| left.0.total_cmp(&right.0));
        assert!(axis.len() >= 4, "{name}: the axis states {axis:?}");
        let last = axis.len() - 1;
        let (low, high) = (axis[1], axis[last - 1]);
        let scale = (high.1.center().y - low.1.center().y) / (high.0 - low.0) as f32;
        let at = |value: f64| low.1.center().y + (value - low.0) as f32 * scale;
        for (index, (value, label)) in axis.iter().enumerate() {
            let expected = at(*value);
            let centred = (label.center().y - expected).abs() <= 0.75;
            let standing = match index {
                0 => (label.bottom() - expected).abs() <= 1.0,
                index if index == last => (label.top() - expected).abs() <= 1.0,
                _ => false,
            };
            assert!(
                centred || standing,
                "{name}: the label for {value} is at {label:?}, and a straight scale puts its \
                 line at {expected}: {axis:?}"
            );
        }
    }
}

/// One error is `1 error`, and the instrument says so once.
///
/// The footer used to repeat the count as its own verdict word beside a
/// `1 E · 0 W` tally, which made three spellings of one fact on one screen.
/// The header's chip is the one that states it; the footer states the
/// finding itself.
#[test]
fn a_count_of_one_is_singular() {
    let mut app = seeded("bridge_cal_step");
    type_into(&mut app, "bridge_cal_step", NAME_FIELD, "sensor_diff_1k");
    let published = published(&mut app, vec2(1000.0, 470.0));
    assert!(
        published.iter().any(|text| text == "1 error"),
        "{published:?}"
    );
    assert_eq!(
        published
            .iter()
            .filter(|text| text.contains("1 error"))
            .count(),
        1,
        "one error is stated once: {published:?}"
    );
    for text in &published {
        assert!(
            !text.contains("(s)") && !text.contains("(ies)"),
            "{text:?} hedges its own count"
        );
    }
}

/// A short recording: 16-bit mono at 8 kHz, eight samples of a ramp.
fn short_take() -> Vec<u8> {
    let samples: Vec<i16> = (0..8).map(|sample| sample * 4_000).collect();
    let data = u32::try_from(samples.len() * 2).expect("a short take");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8_000u32.to_le_bytes());
    bytes.extend_from_slice(&16_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// A file stimulus's line names its file as the stimulus does, relative to
/// the project, for a PWL File and a Wave file alike. With no project folder
/// the files are missing on disk and a run reads the stored copies; the line
/// still names the stored reference, never the copy's place on this machine.
#[test]
fn a_file_stimulus_line_names_the_stored_reference() {
    use rspice_app_state::state::ComponentType;
    use rspice_app_state::state::stimulus_library::definition::{
        StimulusDefinition, StoredDataFile,
    };

    let mut app = seeded("bridge_meas_step");
    let mut wave = StimulusDefinition::new("mic_take", ComponentType::VoltageSourcePwlFile)
        .expect("a stimulus");
    wave.value = "data/mic_take.wav".to_owned();
    wave.params = "chan=0".to_owned();
    wave.data_file = Some(StoredDataFile::new("data/mic_take.wav", short_take()));
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(wave)
        .expect("a unique name");
    for (name, line) in [
        ("bridge_meas_step", "PWL FILE=\"meas/bridge_step_c07.csv\""),
        ("mic_take", "WAVEFILE=\"data/mic_take.wav\" CHAN=0"),
    ] {
        app.state.design.selected_stimulus_definition = Some(name.to_owned());
        let stage = resolve(&mut app.design_cx()).expect("stage");
        assert_eq!(
            stage.spec.as_ref().as_ref().map(String::as_str),
            Ok(line),
            "the line names the stored reference"
        );
        assert!(
            stage.realization.defect.is_none(),
            "the stored copy is read in the missing file's place: {:?}",
            stage.realization.defect
        );
        let published = published(&mut app, vec2(1600.0, 900.0));
        assert!(
            published.iter().any(|text| text == line),
            "the footer states the line: {published:?}"
        );
        assert!(
            !published
                .iter()
                .any(|text| text.contains("stimulus-tables")),
            "nothing names the stored copy's place: {published:?}"
        );
    }
}

/// Text a field refuses is not written, so the line a run writes, which the
/// footer states, and the waveform the plot draws keep what the stimulus
/// holds: `1nn` typed into the rise time leaves both as they were.
#[test]
fn a_refused_field_leaves_the_footer_line_and_the_plot_unchanged() {
    use rspice_app_design::workbench::app::actions::stimulus::commit_field;

    let mut app = seeded("bridge_cal_step");
    let id = held(&app, "bridge_cal_step");
    let before = resolve(&mut app.design_cx()).expect("stage");
    let line = before
        .spec
        .as_ref()
        .clone()
        .expect("a pulse states its line");
    type_into(&mut app, "bridge_cal_step", "tr", "1nn");
    let state = &mut app.state;
    commit_field(
        id,
        &mut state.design.selected_stimulus_definition,
        &mut state.design.stimulus_editor,
        &mut state.model,
        &mut state.workbench,
        ("tr", "1nn"),
    );
    let after = resolve(&mut app.design_cx()).expect("stage");
    assert_eq!(
        after.field("tr"),
        "1nn",
        "what was typed stays in the field"
    );
    assert_eq!(
        after.spec.as_ref().as_ref().ok(),
        Some(&line),
        "the line keeps the stored rise time"
    );
    assert!(
        std::sync::Arc::ptr_eq(&before.realization, &after.realization),
        "the plot draws the waveform it drew before"
    );
    let published = published(&mut app, vec2(1600.0, 900.0));
    assert!(
        published.iter().any(|text| text == &line),
        "the footer states the stored line: {published:?}"
    );
    assert!(
        !published
            .iter()
            .any(|text| text.starts_with("PULSE(") && text.contains("1nn")),
        "{published:?}"
    );
}
