//! The design check run through the whole application: a check that finds errors warns
//! in the notices and opens the Problems page.

use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::app::actions::workspace::design_checks::*;
use rspice_app_state::diagnostics::LogSeverity;
use rspice_app_workbench::workbench::state::workbench_session::PromptPlace;
use rspice_design::drc::DrcResult;
use rspice_design::drc::{DrcLocation, DrcSeverity, DrcViolation, DrcViolationType};

fn finding(severity: DrcSeverity) -> DrcResult {
    let mut violation = DrcViolation::new(
        1,
        DrcViolationType::UnconnectedPin,
        "R1 pin 2 is not connected",
        DrcLocation::Point { x: 0.0, y: 0.0 },
    );
    violation.severity = severity;
    let mut result = DrcResult::new();
    result.add_violation(violation);
    result
}

/// A check that found errors says so in one notice and takes the reader to
/// the Problems page. One that found warnings says so in a notice and leaves
/// the page as it is.
#[test]
fn a_check_that_finds_errors_warns_and_opens_problems() {
    let ctx = egui::Context::default();
    let notices = |state: &AppState| {
        let queued = state.workbench.toasts.queued().iter();
        queued
            .map(|toast| toast.title().to_owned())
            .collect::<Vec<_>>()
    };
    let mut state = AppState::default();
    report(
        &mut state.model,
        &mut state.workbench,
        "Design checks",
        Ok(finding(DrcSeverity::Error)),
    );
    state.drain_notices(&ctx);
    let line = state
        .model
        .log_buffer
        .entries()
        .last()
        .expect("the check is recorded");
    assert_eq!(line.severity, LogSeverity::Warning);
    assert!(
        line.message
            .starts_with("Design checks: 1 error \u{b7} 0 warnings.")
    );
    assert!(state.workbench.console_visible);
    assert_eq!(
        state.workbench.console_page,
        rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Problems
    );
    assert_eq!(
        notices(&state),
        ["Design checks: 1 error \u{b7} 0 warnings."]
    );

    let mut state = AppState::default();
    let page = state.workbench.console_page;
    report(
        &mut state.model,
        &mut state.workbench,
        "Design checks",
        Ok(finding(DrcSeverity::Warning)),
    );
    state.drain_notices(&ctx);
    let line = state
        .model
        .log_buffer
        .entries()
        .last()
        .expect("the check is recorded");
    assert_eq!(line.severity, LogSeverity::Info);
    assert_eq!(state.workbench.console_page, page);
    assert_eq!(
        notices(&state),
        ["Design checks: 0 errors \u{b7} 1 warning."]
    );
}

/// A clean check says so on the status line, as a run states its outcome
/// there. Warnings are a notice: the bar stands right under the page that
/// lists them, and counts them at its start already.
#[test]
fn a_clean_check_answers_on_the_status_line_and_warnings_in_a_notice() {
    let mut state = AppState::default();
    report(
        &mut state.model,
        &mut state.workbench,
        "Cellview checks",
        Ok(DrcResult::new()),
    );
    let said = |state: &AppState| {
        let prompt = state.workbench.prompt.as_ref().expect("the check answers");
        (prompt.text.clone(), prompt.place)
    };
    assert_eq!(
        said(&state),
        (
            "Cellview checks: 0 errors \u{b7} 0 warnings.".to_owned(),
            PromptPlace::Bar
        )
    );
    report(
        &mut state.model,
        &mut state.workbench,
        "Design checks",
        Ok(finding(DrcSeverity::Warning)),
    );
    assert_eq!(
        said(&state),
        (
            "Design checks: 0 errors \u{b7} 1 warning.".to_owned(),
            PromptPlace::Notice(rspice_ui_kit::widgets::Problem::Warning)
        )
    );
}

/// The finding badges painted on the canvas: three-cornered fills in a
/// severity's colour, inside the drawing.
fn badges(user: &crate::workbench::app::veriloga_flow_tests::User) -> usize {
    let palette = rspice_app_workbench::ui::tokens::Tokens::get(&user.ctx).color;
    let canvas = user.expect("Schematic canvas");
    user.shapes
        .iter()
        .filter(|clipped| match &clipped.shape {
            egui::Shape::Path(path) => {
                path.closed
                    && path.points.len() == 3
                    && (path.fill == palette.err || path.fill == palette.warn)
                    && path.points.iter().all(|point| canvas.contains(*point))
            }
            _ => false,
        })
        .count()
}

/// A check marks what it found on the drawing in the default display, over
/// the operating point, without a trip to the display options; only Hidden
/// hides the marks.
#[test]
fn a_check_marks_its_findings_over_the_operating_point() {
    use crate::workbench::RSpiceApp;
    use crate::workbench::session::project_transactions::create_example_project;
    use rspice_app_design::workbench::design::commands::DesignCommand;
    use rspice_app_state::state::{ComponentType, Point, SchematicAnnotationVisibility};
    use rspice_app_state::workbench::examples::EXAMPLES;
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let mut app = RSpiceApp::test_instance();
    create_example_project(&mut app.state, EXAMPLES[0]).expect("the example opens as a project");
    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    user.app.state.workbench.activate(Workspace::Design);
    let r1 = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::Resistor)
        .expect("the example draws a resistor")
        .pos;
    // A resistor of its own inside the loop the circuit draws, on the sheet
    // and connected to nothing.
    user.app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(r1.x, r1.y + 150));
    user.app.state.sync_active_schematic_to_workspace();
    user.app.execute_command_key(ids::ZOOM_FIT);
    user.settle();
    assert_eq!(
        user.app.state.design.schematic_visibility.annotations,
        SchematicAnnotationVisibility::OperatingPoint,
        "the default display"
    );

    user.app
        .execute_command_key(DesignCommand::CheckCellview.key());
    user.settle();
    assert!(badges(&user) > 0, "the check's findings are marked");

    user.app.state.design.schematic_visibility.annotations = SchematicAnnotationVisibility::Hidden;
    user.settle();
    assert_eq!(badges(&user), 0, "Hidden hides them");
}

/// A finding's card answers the select tool once the pointer rests on the
/// mark; one that passes over it opens none. A tool that routes aims at pins,
/// so with the wire tool over an open pin the pin's target tag shows and the
/// card, which would cover the part being wired, does not.
#[test]
fn a_rule_card_shows_to_the_select_tool_and_not_while_wiring() {
    use super::gestures_drawn::Fixture;
    use rspice_app_design::schematic::view::schematic_symbol_context;
    use rspice_app_state::state::{Point, Tool};
    use rspice_schematic_editor::view::coordinates::viewport_from_camera;

    let mut fixture = Fixture::new(false);
    let resistor = fixture.app.state.model.schematic.document().components[0].clone();
    assert!(!resistor.name.is_empty());
    let (pin, at) = schematic_symbol_context(&fixture.app.state)
        .named_terminal_points(&resistor)
        .pop()
        .expect("a resistor has pins");
    let mut result = DrcResult::new();
    result.add_violation(DrcViolation::new(
        1,
        DrcViolationType::UnconnectedPin,
        format!("Pin {}.{pin} is not connected", resistor.name),
        DrcLocation::Terminal {
            component_id: resistor.id,
            component_name: resistor.name.clone(),
            pin_name: pin.clone(),
            point: at,
        },
    ));
    let version = fixture.app.state.model.schematic.topology_version();
    fixture.app.state.model.design_checks.drc_results = Some(result);
    fixture.app.state.model.design_checks.drc_checked_version = version;

    let editor = &fixture.app.state.model.schematic.session.editor;
    let viewport = viewport_from_camera(
        editor.pan,
        editor.zoom,
        egui::Rect::from_min_size(fixture.origin, egui::vec2(600.0, 400.0)),
        1.0,
    );
    let over_pin = egui::Event::PointerMoved(viewport.schematic_to_screen(at));
    let start = viewport.schematic_to_screen(Point::new(at.x + 40, at.y + 60));
    let painted = |output: egui::FullOutput| {
        super::raster_review::painted_text(&output.shapes)
            .into_iter()
            .map(|text| text.text)
            .collect::<Vec<_>>()
    };
    let card = |texts: &[String]| {
        texts
            .iter()
            .any(|text| text.contains("is not connected") || text.starts_with("Fix:"))
    };

    // Longer than a card waits.
    let rested = |fixture: &mut Fixture| {
        for _ in 0..30 {
            fixture.frame(vec![], true);
        }
        painted(fixture.frame_output(vec![], true))
    };
    fixture.frame(vec![over_pin.clone()], true);
    let passing = painted(fixture.frame_output(vec![], true));
    assert!(
        !card(&passing),
        "no card for a passing pointer: {passing:?}"
    );
    let selecting = rested(&mut fixture);
    assert!(
        card(&selecting),
        "the select tool shows the card: {selecting:?}"
    );

    fixture.app.state.model.schematic.arm_tool(Tool::Wire);
    let button = |pressed| egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![egui::Event::PointerMoved(start), button(true)], true);
    fixture.frame(vec![button(false)], true);
    assert!(
        fixture
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .wire_drawing
            .active,
        "the click started a wire"
    );
    fixture.frame(vec![over_pin], true);
    let wiring = rested(&mut fixture);
    assert!(
        wiring.contains(&format!("Pin {}.{pin}", resistor.name)),
        "the pin's target tag: {wiring:?}"
    );
    assert!(!card(&wiring), "no rule card while wiring: {wiring:?}");
}
