//! Design's Setup page through the real store: what it lists, a value typed
//! there as the Variables page takes it, and Run committing a value still
//! being typed.

use super::*;
use crate::state::{DesignVariable, SavedOutput, SavedOutputCompatibility};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;
use crate::workbench::surfaces::simulate::drafts;
use crate::workbench::surfaces::simulate::fixtures::plan_id;
use rspice_ui_kit::raster::HeadlessContext as _;

/// The test instance's plan with one variable, `rload` at `10k`, and one
/// plotted output, `vout`, added through the store.
fn seeded() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    let plan = plan_id(&harness.model);
    let variable = DesignVariable::new(
        "rload",
        "10k",
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a valid variable");
    let content = &mut harness.model.workspace.content;
    content
        .add_design_variable(plan, variable)
        .expect("the plan accepts the variable");
    let output = SavedOutput::new(
        "vout",
        "V(out)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output");
    content
        .add_saved_output(plan, output)
        .expect("the plan accepts the output");
    harness
}

/// The variable `rload`'s value as the plan holds it, which the Variables
/// page shows.
fn stored_value(harness: &FeatureHarness<SimulateFeature>) -> String {
    harness
        .model
        .workspace
        .content
        .plan_data(plan_id(&harness.model))
        .and_then(|payload| {
            payload
                .design_variables
                .iter()
                .find(|variable| variable.name == "rload")
        })
        .map(|variable| variable.expression.clone())
        .expect("the plan holds rload")
}

/// `rload`'s value cell opened as a click opens it, and `text` typed over
/// what it opened on, still open.
fn typed(harness: &mut FeatureHarness<SimulateFeature>, text: &str) -> OpenValue {
    let rows = variable_rows(&harness.model);
    apply(&mut harness.cx(), Act::OpenValue(rows[0].id), &rows);
    let open = harness
        .state
        .setup_panel
        .value
        .as_mut()
        .expect("the value opens");
    assert_eq!(open.text, "10k", "it opens on the stored value");
    text.clone_into(&mut open.text);
    open.clone()
}

#[test]
fn the_page_lists_the_tests_analyses_variables_and_outputs() {
    let mut harness = seeded();
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let mut listed = Vec::new();
    let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
        show(&mut harness.cx(), ui);
        listed = kept_plan_rows(ui, &harness.model)
            .expect("the plan resolves")
            .iter()
            .map(|row| row.id)
            .collect();
    });

    let planned = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves")
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    assert!(!planned.is_empty(), "the test instance plans an analysis");
    assert_eq!(listed, planned, "every analysis, in the plan's order");
    let variables = variable_rows(&harness.model);
    assert_eq!(
        variables
            .iter()
            .map(|row| (row.name.as_str(), row.expression.as_str()))
            .collect::<Vec<_>>(),
        [("rload", "10k")]
    );
    let outputs = output_rows(&harness.model);
    assert_eq!(
        outputs
            .iter()
            .map(|row| (row.name.as_str(), row.plot, row.value))
            .collect::<Vec<_>>(),
        [("vout", true, None)],
        "no run has given it a value"
    );
}

/// Each of the three heads has its Add in sight, and a click on it asks for
/// that section's command.
#[test]
fn each_head_adds_to_its_section() {
    use crate::workbench::framework::feature::Execute;

    let mut harness = seeded();
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let frame = |harness: &mut FeatureHarness<SimulateFeature>, events| {
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(320.0, 640.0),
                )),
                events,
                ..Default::default()
            },
            |ui| show(&mut harness.cx(), ui),
        )
    };
    frame(&mut harness, Vec::new());
    for (section, command) in [
        (Section::Analyses, SimulateCommand::AddAnalysis),
        (
            Section::Variables,
            SimulateCommand::Page(SimulationPage::Variables),
        ),
        (
            Section::Outputs,
            SimulateCommand::Page(SimulationPage::Outputs),
        ),
    ] {
        let bounds = frame(&mut harness, Vec::new())
            .platform_output
            .accesskit_update
            .expect("an accessibility tree")
            .nodes
            .into_iter()
            .find(|(_, node)| node.label() == Some(section.add_label()))
            .and_then(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("{section:?} has its Add"));
        let at = Pos2::new(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut harness,
            vec![egui::Event::PointerMoved(at), press(true), press(false)],
        );
        assert_eq!(
            harness.wb.outbox.take::<Execute>().map(|Execute(key)| key),
            Some(command.key()),
            "{section:?}"
        );
    }
}

#[test]
fn a_value_typed_on_the_page_is_the_variables_pages_value_as_one_step_of_undo() {
    let mut harness = seeded();

    let open = typed(&mut harness, "2k");
    apply(&mut harness.cx(), Act::CommitValue(open), &[]);

    assert_eq!(stored_value(&harness), "2k");
    assert!(harness.state.setup_panel.refused.is_none());
    harness.model.undo_simulation_setup();
    assert_eq!(stored_value(&harness), "10k", "one Undo takes it back");
}

#[test]
fn a_value_the_variables_page_refuses_is_refused_with_its_reason_and_kept() {
    let mut harness = seeded();

    let open = typed(&mut harness, " ");
    apply(&mut harness.cx(), Act::CommitValue(open), &[]);

    assert_eq!(stored_value(&harness), "10k", "nothing commits");
    let refused = harness
        .state
        .setup_panel
        .refused
        .clone()
        .expect("the value is refused");
    assert_eq!(refused.reason, "rload needs a value.");
    assert_eq!(refused.text, " ", "the cell keeps what was typed");
}

/// A shared variable is listed first, and a value typed on its row is the
/// shared value every test reads, one step of Undo.
#[test]
fn a_shared_variable_is_listed_and_its_value_is_typed_for_every_test() {
    let mut harness = seeded();
    let vdd = DesignVariable::new(
        "VDD",
        "1.8",
        DesignVariableQuantity::Voltage,
        "",
        None,
        false,
    )
    .expect("a valid variable");
    harness
        .model
        .edit_shared_variables("adding the shared variable VDD", |shared| {
            shared.push(vdd);
            Ok(())
        })
        .expect("the variable is shared");
    let rows = variable_rows(&harness.model);
    assert_eq!(
        rows.iter()
            .map(|row| (row.name.as_str(), row.shared))
            .collect::<Vec<_>>(),
        [("VDD", true), ("rload", false)]
    );

    apply(&mut harness.cx(), Act::OpenValue(rows[0].id), &rows);
    let mut open = harness
        .state
        .setup_panel
        .value
        .clone()
        .expect("the value opens");
    "1.2".clone_into(&mut open.text);
    apply(&mut harness.cx(), Act::CommitValue(open), &[]);
    assert_eq!(
        harness.model.sim_setup.shared_variables[0].expression,
        "1.2"
    );
    harness.model.undo_simulation_setup();
    assert_eq!(
        harness.model.sim_setup.shared_variables[0].expression, "1.8",
        "one Undo takes it back"
    );
}

#[test]
fn run_commits_a_value_still_being_typed() {
    let mut harness = seeded();
    typed(&mut harness, "3k");

    drafts::commit_open_drafts(&mut harness.cx()).expect("the value reads");

    assert_eq!(stored_value(&harness), "3k");
    assert!(harness.state.setup_panel.value.is_none(), "the cell closed");
}

/// `text` typed into `rload`'s value and Enter pressed, which closes the
/// cell whether the test takes the value or not.
fn entered(harness: &mut FeatureHarness<SimulateFeature>, text: &str) {
    typed(harness, text);
    let open = harness
        .state
        .setup_panel
        .value
        .take()
        .expect("the cell is open");
    apply(&mut harness.cx(), Act::CommitValue(open), &[]);
}

/// A value the test refused at Enter stops Run once its cell has closed,
/// and the status line names it: Run does not go ahead on the old value.
#[test]
fn run_is_refused_while_a_refused_value_stands() {
    let mut harness = seeded();
    entered(&mut harness, "1k)(");

    let refusal = drafts::commit_open_drafts(&mut harness.cx()).expect_err("Run does not start");

    assert!(
        refusal.starts_with("The value of rload was not set:"),
        "{refusal}"
    );
    assert_eq!(stored_value(&harness), "10k");
}

/// Escape puts back a value the test refused once its cell has closed, as
/// it does while the cell is open, and Run goes ahead on the stored value.
#[test]
fn escape_puts_back_a_refused_value_after_its_cell_closed() {
    let mut harness = seeded();
    entered(&mut harness, "1k)(");
    assert!(harness.state.setup_panel.refused.is_some());

    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: Some(egui::Key::Escape),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let _ = ctx.run_headless(
        egui::RawInput {
            events: vec![escape],
            ..Default::default()
        },
        |ui| show(&mut harness.cx(), ui),
    );

    assert!(
        harness.state.setup_panel.refused.is_none(),
        "the refused text is gone"
    );
    drafts::commit_open_drafts(&mut harness.cx()).expect("Run goes ahead");
    assert_eq!(stored_value(&harness), "10k");
}

#[test]
fn the_plot_tick_is_one_step_of_undo() {
    let mut harness = seeded();
    let id = output_rows(&harness.model)[0].id;

    apply(&mut harness.cx(), Act::Plot(id, false), &[]);

    assert!(!output_rows(&harness.model)[0].plot);
    harness.model.undo_simulation_setup();
    assert!(
        output_rows(&harness.model)[0].plot,
        "one Undo ticks it again"
    );
}
