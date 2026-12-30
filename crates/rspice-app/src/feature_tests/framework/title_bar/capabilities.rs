//! Tests for what the menus reach beyond the plain edits: selecting every
//! object of a kind, stepping back through the views a canvas showed,
//! highlighting a net, copying a picture of the drawing and annotating a
//! transient's voltages.

use super::*;
use rspice_app_design::schematic::view::sheet_visibility::{
    SchematicObjectKind, SelectionFilterKind,
};
use rspice_app_hardcopy::workbench::hardcopy::commands::HardcopyCommand;
use rspice_app_state::state::{
    ComponentType, DesignNote, DesignNoteKind, DocumentationShape, DocumentationShapeGeometry,
    Point, Selection,
};
use rspice_app_workbench::workbench::framework::dialogs::DialogKey;
use rspice_app_workbench::workbench::framework::requests::ClipboardImage;

/// A sheet holding objects of every kind Edit ▸ Select ▸ names, each kind's
/// expected selection beside it.
fn sheet_with_every_kind() -> (RSpiceApp, Vec<(SchematicObjectKind, Selection)>) {
    let mut app = title_test_app();
    let schematic = &mut app.state.model.schematic;
    let resistor = schematic.add_component(ComponentType::Resistor, Point::new(0, 0));
    let ground = schematic.add_component(ComponentType::Ground, Point::new(0, 100));
    let pin = schematic.add_component(ComponentType::Port, Point::new(-100, 0));
    let wire = schematic
        .add_wire(vec![Point::new(-100, 0), Point::new(-40, 0)])
        .expect("a wire is added");
    let label = schematic.add_net_label(Point::new(-70, 0), "IN".to_owned());
    let document = schematic.document_mut_for_test();
    document.design_notes.push(
        DesignNote::new(900, Point::new(0, 200), DesignNoteKind::PlainText, "note")
            .expect("valid note"),
    );
    document.documentation_shapes.push(
        DocumentationShape::new(
            901,
            DocumentationShapeGeometry::Line {
                start: Point::new(0, 300),
                end: Point::new(100, 300),
            },
        )
        .expect("valid line"),
    );
    let expect = |fill: &dyn Fn(&mut Selection)| {
        let mut selection = Selection::default();
        fill(&mut selection);
        selection
    };
    let expected = vec![
        (
            SchematicObjectKind::Instances,
            expect(&|selection| {
                selection.select_component(resistor);
                selection.select_component(ground);
            }),
        ),
        (
            SchematicObjectKind::Wires,
            expect(&|selection| selection.select_wire(wire)),
        ),
        (
            SchematicObjectKind::NetLabels,
            expect(&|selection| selection.select_net_label(label)),
        ),
        (
            SchematicObjectKind::Pins,
            expect(&|selection| selection.select_component(pin)),
        ),
        (
            SchematicObjectKind::Text,
            expect(&|selection| selection.select_design_note(900)),
        ),
        (
            SchematicObjectKind::Shapes,
            expect(&|selection| selection.select_documentation_shape(901)),
        ),
    ];
    (app, expected)
}

/// Each Edit ▸ Select ▸ row selects every object of its kind on the sheet
/// and nothing else, in place of what was selected, whatever the selection
/// filter lets a click pick.
#[test]
fn select_by_kind_selects_exactly_that_kind() {
    let (mut app, expected) = sheet_with_every_kind();
    assert_eq!(
        expected.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
        SchematicObjectKind::ALL
    );
    app.state.design.schematic_selection_filter.instances = false;
    app.execute(ids::SELECT_ALL);
    for (kind, selection) in expected {
        let key = DesignCommand::SelectOfKind(kind).key();
        assert_eq!(
            app.availability(key),
            CommandAvailability::Available,
            "{kind:?}"
        );
        app.execute(key);
        assert_eq!(
            app.state.model.schematic.session.editor.selection, selection,
            "{kind:?}"
        );
    }
}

/// Edit ▸ Selection filter's ticks are the filter: unticking Wires and buses
/// keeps every wire out of Select all, ticking it lets them back in.
#[test]
fn the_selection_filter_ticks_keep_a_kind_out_of_select_all() {
    let (mut app, _) = sheet_with_every_kind();
    let wires = DesignCommand::SelectionFilter(SelectionFilterKind::WiresAndBuses).key();
    assert_eq!(app.command_checked(wires), Some(true));

    app.execute(wires);
    assert_eq!(app.command_checked(wires), Some(false));
    app.execute(ids::SELECT_ALL);
    let selection = &app.state.model.schematic.session.editor.selection;
    assert!(selection.wires.is_empty());
    assert!(!selection.components.is_empty());
    assert!(!selection.net_labels.is_empty());

    app.execute(wires);
    assert_eq!(app.command_checked(wires), Some(true));
    app.execute(ids::SELECT_ALL);
    assert!(
        !app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .is_empty()
    );
}

/// A kind the sheet has none of is offered greyed, saying so.
#[test]
fn select_by_kind_is_grey_for_a_kind_the_sheet_lacks() {
    let mut app = title_test_app();
    app.state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    assert!(app.is_enabled(DesignCommand::SelectOfKind(SchematicObjectKind::Instances).key()));
    assert_eq!(
        app.availability(DesignCommand::SelectOfKind(SchematicObjectKind::Pins).key()),
        CommandAvailability::Disabled("the sheet has no pins")
    );
}

/// One frame of the schematic canvas, `time` seconds into the session.
fn canvas_frame(ctx: &Context, app: &mut RSpiceApp, time: f64) {
    let _ = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            time: Some(time),
            ..Default::default()
        },
        |ui| {
            rspice_app_design::schematic::view::render_schematic_view(
                ui,
                &mut app.state.canvas_frame(),
                None,
            )
        },
    );
}

/// Zoom previous steps the canvas back through the views it showed, newest
/// first, and is grey once there is none left to go back to.
#[test]
fn zoom_previous_steps_back_through_the_views_the_canvas_showed() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = title_test_app();
    app.state.workbench.activate(Workspace::Design);
    let view = |app: &RSpiceApp| {
        let editor = &app.state.model.schematic.session.editor;
        (editor.zoom, editor.pan)
    };
    let key = ids::ZOOM_PREVIOUS;
    canvas_frame(&ctx, &mut app, 0.0);
    let opened = view(&app);
    assert_eq!(
        app.availability(key),
        CommandAvailability::Disabled("the view has not changed yet")
    );

    app.execute(ids::ZOOM_IN);
    canvas_frame(&ctx, &mut app, 1.0);
    let nearer = view(&app);
    app.execute(ids::ZOOM_IN);
    canvas_frame(&ctx, &mut app, 2.0);
    assert_ne!(view(&app), nearer);
    assert_ne!(nearer, opened);

    assert!(app.is_enabled(key));
    app.execute(key);
    canvas_frame(&ctx, &mut app, 3.0);
    assert_eq!(view(&app), nearer);
    app.execute(key);
    canvas_frame(&ctx, &mut app, 4.0);
    assert_eq!(view(&app), opened);
    assert!(!app.is_enabled(key));
}

/// The Results workspace over a finished transient, `V(out)` on the Waves
/// sheet with its pane active, and the key of the analysis it draws.
fn waveform_sheet_app() -> (
    RSpiceApp,
    rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey,
) {
    use rspice_app_results::workbench::documents::result_document::{
        AnalysisPresentationKey, WavePanePresentationKey,
    };
    use rspice_app_state::state::{AnalysisResult, AnalysisType, RetainedTrace};
    let mut app = title_test_app();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Results);
    let time: Vec<f64> = (0..=200).map(|step| f64::from(step) * 5.0e-6).collect();
    let volts: Vec<f64> = time
        .iter()
        .map(|t| 5.0 + 0.9 * (std::f64::consts::TAU * 2.0e3 * t).sin())
        .collect();
    app.state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient")
            .with_waveforms(vec![RetainedTrace::new("V(out)", time, volts, "#ffbd2e")]),
    );
    app.state.model.simulation.view.active_analysis_idx = Some(0);
    let run = app
        .state
        .model
        .simulation
        .active_run()
        .expect("retained run");
    let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    let session = &mut app.state.results.results.session;
    session.viewer = rspice_app_results::workbench::documents::result_document::ResultViewer::Waves;
    session.active_wave_pane = Some(WavePanePresentationKey {
        analysis,
        unit: "V".to_owned(),
    });
    (app, analysis)
}

/// One frame of the Results workspace, `time` seconds into the session.
fn results_frame(ctx: &Context, app: &mut RSpiceApp, time: f64) {
    let _ = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            time: Some(time),
            ..Default::default()
        },
        |ui| {
            rspice_app_results::workbench::documents::result_document::show(
                ui,
                &mut app.state.results_parts(),
                &mut app.simulation_controller,
            );
        },
    );
}

/// Zoom previous steps a waveform sheet back through the windows it showed,
/// newest first, the way it steps a drawing back, and is grey once there is
/// none left to go back to.
#[test]
fn zoom_previous_steps_a_waveform_sheet_back_through_the_views_it_showed() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let (mut app, analysis) = waveform_sheet_app();
    let view = |app: &RSpiceApp| {
        let pane = app.state.results.results.session.analysis_plot_view_pane(
            rspice_app_results::workbench::documents::result_document::ResultViewer::Waves,
            analysis,
            0,
        );
        (pane.x, pane.y)
    };
    let key = ids::ZOOM_PREVIOUS;
    results_frame(&ctx, &mut app, 0.0);
    let opened = view(&app);
    assert_eq!(
        app.availability(key),
        CommandAvailability::Disabled("the view has not changed yet")
    );

    app.execute(ids::ZOOM_IN);
    results_frame(&ctx, &mut app, 1.0);
    let nearer = view(&app);
    app.execute(ids::ZOOM_IN);
    results_frame(&ctx, &mut app, 2.0);
    assert_ne!(view(&app), nearer);
    assert_ne!(nearer, opened);

    assert!(app.is_enabled(key));
    app.execute(key);
    results_frame(&ctx, &mut app, 3.0);
    assert_eq!(view(&app), nearer);
    app.execute(key);
    results_frame(&ctx, &mut app, 4.0);
    assert_eq!(view(&app), opened);
    assert!(!app.is_enabled(key));
}

/// Zoom next goes forward again through the views Zoom previous stepped a
/// waveform sheet back from, and a view of the reader's own ends the way
/// forward.
#[test]
fn zoom_next_goes_forward_through_the_views_zoom_previous_left() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let (mut app, analysis) = waveform_sheet_app();
    let view = |app: &RSpiceApp| {
        let pane = app.state.results.results.session.analysis_plot_view_pane(
            rspice_app_results::workbench::documents::result_document::ResultViewer::Waves,
            analysis,
            0,
        );
        (pane.x, pane.y)
    };
    let next = ResultsCommand::ZoomNext.key();
    results_frame(&ctx, &mut app, 0.0);
    assert_eq!(
        app.availability(next),
        CommandAvailability::Disabled("Zoom previous has not stepped back from a later view")
    );
    app.execute(ids::ZOOM_IN);
    results_frame(&ctx, &mut app, 1.0);
    app.execute(ids::ZOOM_IN);
    results_frame(&ctx, &mut app, 2.0);
    let nearest = view(&app);

    app.execute(ids::ZOOM_PREVIOUS);
    results_frame(&ctx, &mut app, 3.0);
    app.execute(ids::ZOOM_PREVIOUS);
    results_frame(&ctx, &mut app, 4.0);
    let opened = view(&app);
    app.execute(next);
    results_frame(&ctx, &mut app, 5.0);
    let nearer = view(&app);
    assert_ne!(nearer, opened);
    app.execute(next);
    results_frame(&ctx, &mut app, 6.0);
    assert_eq!(view(&app), nearest);
    assert!(!app.is_enabled(next));

    // Back once, forward once more is offered; a zoom of the reader's own
    // takes it away.
    app.execute(ids::ZOOM_PREVIOUS);
    results_frame(&ctx, &mut app, 7.0);
    assert_eq!(view(&app), nearer);
    assert!(app.is_enabled(next));
    app.execute(ids::ZOOM_OUT);
    results_frame(&ctx, &mut app, 8.0);
    assert!(!app.is_enabled(next));
}

/// Highlight net lights the net a selected wire is on, the one the canvas
/// lights when the wire is clicked, and says why it cannot when the
/// selection names no net or more than one.
#[test]
fn highlight_net_lights_the_net_the_selection_is_on() {
    let mut app = title_test_app();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    let key = DesignCommand::HighlightNet.key();
    assert_eq!(
        app.availability(key),
        CommandAvailability::Disabled("select a wire, a net label or a pin")
    );

    app.execute(DesignCommand::SelectOfKind(SchematicObjectKind::Wires).key());
    assert_eq!(
        app.availability(key),
        CommandAvailability::Disabled("the selection is on more than one net")
    );

    let wire = app.state.model.schematic.document().wires[0].id;
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_wire(wire);
    assert!(app.is_enabled(key));
    app.execute(key);
    let highlight = &app.state.model.schematic.session.editor.net_highlight;
    assert!(highlight.active);
    assert!(highlight.highlighted_wires.contains(&wire));
    assert_eq!(
        highlight.selected_net_name.as_deref(),
        rspice_app_design::schematic::view::selected_net(
            &app.state.model,
            app.state.design.schematic_visibility.net_highlighting,
        )
        .ok()
        .as_deref()
    );
}

/// Copy as image draws the selection, or with nothing selected the whole
/// sheet in view, through the hardcopy renderer and leaves the picture for
/// the clipboard: ink on a white border, the selection's picture the smaller.
/// It is drawn while the window goes on, and the status bar says that it was
/// copied, or that it was not, only once the clipboard has answered.
#[test]
fn copy_as_image_draws_the_selection_or_else_the_view() {
    let mut app = title_test_app();
    let schematic = &mut app.state.model.schematic;
    let resistor = schematic.add_component(ComponentType::Resistor, Point::new(0, 0));
    schematic
        .add_wire(vec![Point::new(-300, 0), Point::new(-40, 0)])
        .expect("a wire is added");
    app.state.workbench.activate(Workspace::Design);
    let reference = app.state.model.workspace.content.active_view.clone();
    app.state.workbench.documents.activate(
        rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId::CellView(
            reference,
        ),
    );
    let key = HardcopyCommand::CopyAsImage.key();
    assert_eq!(app.availability(key), CommandAvailability::Available);
    let ctx = title_test_ctx();
    let frame = |app: &mut RSpiceApp| {
        crate::workbench::features::render_dialog(app, &ctx, DialogKey("hardcopy.hardcopy"));
    };
    let copy = |app: &mut RSpiceApp| {
        app.execute(key);
        for _ in 0..1_000 {
            frame(app);
            if let Some(picture) = app.state.workbench.outbox.take::<ClipboardImage>() {
                return picture;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!(
            "no picture: {:?}",
            app.state.workbench.prompt.as_ref().map(|p| &p.text)
        )
    };
    let said = |app: &RSpiceApp| {
        let prompt = app.state.workbench.prompt.as_ref();
        prompt.map(|prompt| prompt.text.to_string())
    };

    let view = copy(&mut app);
    frame(&mut app);
    assert!(
        !said(&app).is_some_and(|said| said.starts_with("Copied")),
        "copied before the clipboard took it"
    );
    view.taken.set(Err("it is in use".to_owned())).unwrap();
    frame(&mut app);
    assert!(!said(&app).is_some_and(|said| said.starts_with("Copied")));
    let view = view.image;
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(resistor);
    let selection = copy(&mut app);
    selection.taken.set(Ok(())).unwrap();
    frame(&mut app);
    let selection = selection.image;
    for image in [&view, &selection] {
        let [width, height] = image.size;
        assert_eq!(image.pixels[0], egui::Color32::WHITE);
        assert_eq!(image.pixels[width * height - 1], egui::Color32::WHITE);
        assert!(
            image
                .pixels
                .iter()
                .any(|pixel| pixel.r() < 128 && pixel.a() == 255),
            "a picture with no ink"
        );
    }
    assert!(
        selection.size[0] < view.size[0] / 2 && selection.size[1] < view.size[1] / 2,
        "the selection {:?} against the view {:?}",
        selection.size,
        view.size
    );
    assert_eq!(
        said(&app),
        Some(format!(
            "Copied the selection as a {} \u{00d7} {} picture.",
            selection.size[0], selection.size[1]
        ))
    );
}

/// Annotate transient voltages is a check-mark row beside the DC one: it
/// takes the DC operating point's place on the canvas, says in the status bar
/// which instant it reads (or why there is none), and turning it off again
/// puts back the operating point it took the place of.
#[test]
fn annotate_transient_voltages_takes_the_operating_points_place() {
    let mut app = title_test_app();
    let transient = DesignCommand::AnnotateTransientVoltages.key();
    let dc = DesignCommand::AnnotateOperatingPoint.key();
    assert!(app.is_enabled(transient));
    assert_eq!(
        (app.checked(transient), app.checked(dc)),
        (Some(false), Some(true))
    );

    app.execute(transient);
    assert_eq!(
        (app.checked(transient), app.checked(dc)),
        (Some(true), Some(false))
    );
    assert_eq!(
        app.state
            .workbench
            .prompt
            .as_ref()
            .map(|prompt| &*prompt.text),
        Some("No transient result is selected: run a transient analysis to annotate its voltages.")
    );

    app.execute(transient);
    assert_eq!(
        (app.checked(transient), app.checked(dc)),
        (Some(false), Some(true))
    );
}
