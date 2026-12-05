//! The rule setup dialog drawn through a whole application.

use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::app::dialogs::rule_setup::*;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::drc::DeckIssue;
use rspice_design::drc::DrcSeverity;
use rspice_design::drc::DrcViolationType;

/// Apply the draft as the dialog's Apply does, over the whole state.
fn apply_rule_setup(state: &mut AppState) {
    let review_markers = state.design.schematic_visibility.review_markers;
    rspice_app_design::workbench::app::dialogs::rule_setup::apply_rule_setup(
        &mut state.design.rule_setup,
        review_markers,
        &mut state.model,
        &mut state.runs,
    )
    .expect("the draft applies");
}

#[test]
fn the_dialog_opens_on_the_projects_deck_and_applies_its_draft() {
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .workspace
        .content
        .design_rules
        .set_severity(DrcViolationType::DanglingWire, DrcSeverity::Error)
        .expect("a dangling wire may be promoted");
    open_rule_setup(
        &mut app.state.design.rule_setup,
        &app.state.model,
        &mut app.state.workbench,
        &app.state.platform,
    );
    assert!(app.state.design.rule_setup.open);
    assert_eq!(
        app.state.design.rule_setup.draft,
        *app.state.model.workspace.content.design_rules
    );

    app.state
        .design
        .rule_setup
        .draft
        .set_severity(DrcViolationType::FloatingNode, DrcSeverity::Info)
        .expect("a floating node may be demoted");
    app.state.model.workspace.content.project_metadata_dirty = false;
    apply_rule_setup(&mut app.state);
    assert!(!app.state.design.rule_setup.open);
    assert!(app.state.model.workspace.content.project_metadata_dirty);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .design_rules
            .severity(DrcViolationType::FloatingNode),
        Some(DrcSeverity::Info)
    );
}

/// Apply is one step of Undo: Edit, Undo brings the deck Apply replaced back,
/// and Edit, Redo the applied one.
#[test]
fn one_undo_takes_back_an_applied_deck() {
    let mut app = RSpiceApp::test_instance();
    let severity = |app: &RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .design_rules
            .severity(DrcViolationType::FloatingNode)
    };
    assert_eq!(severity(&app), None, "the rule starts at its default");
    open_rule_setup(
        &mut app.state.design.rule_setup,
        &app.state.model,
        &mut app.state.workbench,
        &app.state.platform,
    );
    app.state
        .design
        .rule_setup
        .draft
        .set_severity(DrcViolationType::FloatingNode, DrcSeverity::Info)
        .expect("a floating node may be demoted");
    apply_rule_setup(&mut app.state);
    assert_eq!(severity(&app), Some(DrcSeverity::Info));

    app.execute_command_key(ids::UNDO);
    assert_eq!(severity(&app), None, "the deck Apply replaced is back");

    app.execute_command_key(ids::REDO);
    assert_eq!(severity(&app), Some(DrcSeverity::Info));
}

#[test]
fn a_deck_this_build_cannot_read_opens_for_inspection_only() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.design_rules =
        serde_json::from_str(r#"{"schema_version":9}"#).expect("a stored deck always reads");
    open_rule_setup(
        &mut app.state.design.rule_setup,
        &app.state.model,
        &mut app.state.workbench,
        &app.state.platform,
    );
    assert!(matches!(
        unread_issue(&app.state.design.rule_setup.draft),
        Some(DeckIssue::UnsupportedSchema { version: 9 })
    ));
}

/// What the Problems tab says of the findings, frame by frame, until it
/// says `wanted`; the last thing it said.
fn problems_tab_until(
    user: &mut crate::workbench::app::veriloga_flow_tests::User,
    wanted: &str,
) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut said = None;
    while std::time::Instant::now() < deadline {
        user.frame(Vec::new());
        said = user
            .named
            .iter()
            .map(|(name, _)| name)
            .find(|name| name.starts_with("Problems, "))
            .cloned();
        if said.as_deref() == Some(wanted) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    said
}

/// A rule promoted in Design rule setup shows at its new severity as soon as
/// the deck is applied, and again at its old one after Undo: the drawing in
/// front is checked again under the deck, as KiCad recolours its markers
/// when its severities change. It used to keep the old severity, with the
/// Problems count reading every finding stale, until the next edit.
#[test]
fn an_applied_deck_restates_the_drawing_in_front() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Design);
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    // A loose resistor: two open legs, each a warning by default.
    user.place(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(600, 600),
    );
    let warned = "Problems, 0 errors \u{b7} 2 warnings";
    assert_eq!(
        problems_tab_until(&mut user, warned).as_deref(),
        Some(warned)
    );

    user.app.execute_command_key(
        rspice_app_design::workbench::design::commands::DesignCommand::RuleSetup.key(),
    );
    user.settle();
    user.app
        .state
        .design
        .rule_setup
        .draft
        .set_severity(DrcViolationType::UnconnectedPin, DrcSeverity::Error)
        .expect("an open pin may be promoted");
    user.settle();
    user.click(PRIMARY);
    assert!(
        !user.app.state.design.rule_setup.open,
        "Apply closes the form"
    );
    let promoted = "Problems, 2 errors \u{b7} 0 warnings";
    assert_eq!(
        problems_tab_until(&mut user, promoted).as_deref(),
        Some(promoted)
    );

    user.app.execute_command_key(ids::UNDO);
    assert_eq!(
        problems_tab_until(&mut user, warned).as_deref(),
        Some(warned)
    );
}

/// A rule switched Off in Design rule setup reports nothing: its findings
/// leave the Problems count and the canvas once the deck is applied, and the
/// project's deck stores the rule as Off. Virtuoso's rule setup ignores a
/// check and KiCad's sets it to Ignore; the lowest a rule went here was
/// Info, which still listed and marked every finding.
#[test]
fn a_rule_switched_off_reports_nothing() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Design);
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    // A loose resistor: two open legs, each a warning by default.
    user.place(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(600, 600),
    );
    let warned = "Problems, 0 errors \u{b7} 2 warnings";
    assert_eq!(
        problems_tab_until(&mut user, warned).as_deref(),
        Some(warned)
    );

    user.app.execute_command_key(
        rspice_app_design::workbench::design::commands::DesignCommand::RuleSetup.key(),
    );
    user.settle();
    let select = "Project severity for Unconnected pin";
    let at = user.expect(select);
    user.click(select);
    // The list drops under the select it belongs to; the Lowest allowed
    // column beside it says Off too.
    let off = user
        .named
        .iter()
        .find(|(name, rect)| {
            name == "Off" && rect.min.y >= at.max.y && (rect.min.x - at.min.x).abs() < 20.0
        })
        .map(|(_, rect)| *rect)
        .expect("the list offers Off");
    user.press(off.center(), egui::PointerButton::Primary);
    user.settle();
    user.click(PRIMARY);
    assert!(
        !user.app.state.design.rule_setup.open,
        "Apply closes the form"
    );
    assert_eq!(
        user.app
            .state
            .model
            .workspace
            .content
            .design_rules
            .severity(DrcViolationType::UnconnectedPin),
        Some(DrcSeverity::Off)
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let counted = |user: &crate::workbench::app::veriloga_flow_tests::User| {
        user.named
            .iter()
            .map(|(name, _)| name.clone())
            .find(|name| name.starts_with("Problems, "))
    };
    while counted(&user).is_some() && std::time::Instant::now() < deadline {
        user.frame(Vec::new());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(counted(&user), None, "the open legs are no longer counted");
    assert!(user.find("Problems").is_some(), "the Problems tab is drawn");
}
