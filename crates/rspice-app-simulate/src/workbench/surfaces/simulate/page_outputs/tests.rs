//! The Outputs table through the real store: an output added by name and
//! expression, edits refused with the reason, ticks across a selection, a
//! limit that is Verify's specification, the Save menu's choices, signals
//! picked on the schematic, and Delete, Duplicate and Paste as one Undo step
//! each.

use rspice_results::specification::SpecificationComparison;
use rspice_simulation_contract::saved_output::SavedOutputDisplayIntent;

use rspice_app_workbench::workbench::state::schematic_pick::{PickKind, PickRequest};

use super::cells::NO_ANALYSIS;
use super::edit::{self, SaveChoice};
use super::{Col, OpenCell, PICK_OWNER, Row, begin_add, take_picks};
use crate::product::SavedOutputId;
use crate::state::{OutputSelectionMode, SavedOutput, SavedOutputCompatibility};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::simulate::test_host::SimulateTestHost;
use crate::workbench::state::Workspace;

fn plan_id(harness: &FeatureHarness<SimulateFeature>) -> crate::product::SimulationPlanId {
    edit::plan_id(&harness.model).expect("the test instance has a plan")
}

fn outputs(harness: &FeatureHarness<SimulateFeature>) -> Vec<SavedOutput> {
    harness
        .model
        .workspace
        .content
        .plan_data(plan_id(harness))
        .map(|payload| payload.saved_outputs.clone())
        .unwrap_or_default()
}

fn revision(harness: &FeatureHarness<SimulateFeature>) -> crate::product::ObjectRevision {
    harness
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .expect("the test instance has a plan")
        .revision()
}

/// Type `text` into `col` of `row` and commit it, as Enter does.
fn type_into(
    harness: &mut FeatureHarness<SimulateFeature>,
    row: Row,
    col: Col,
    text: &str,
) -> Result<(), String> {
    let cell = OpenCell {
        row,
        col,
        text: text.to_owned(),
        focus: false,
    };
    edit::close_cell(&mut harness.cx(), cell)
}

/// Add an output through the new row, as Add output and two cells do.
fn add(
    harness: &mut FeatureHarness<SimulateFeature>,
    name: &str,
    expression: &str,
) -> SavedOutputId {
    super::add_output(&mut harness.cx(), name, expression).expect("the row is taken");
    outputs(harness)
        .iter()
        .find(|output| output.name == name)
        .map(|output| output.id)
        .expect("the row is an output")
}

#[test]
fn add_output_opens_the_name_then_the_expression_makes_the_row_an_output() {
    let mut harness = SimulateTestHost::harness();
    begin_add(&mut harness.cx());
    let open = harness.state.outputs.open.clone().expect("the name opens");
    assert_eq!((open.row, open.col), (Row::New, Col::Name));

    type_into(&mut harness, Row::New, Col::Name, "gain_db").unwrap();
    assert!(
        outputs(&harness).is_empty(),
        "a name alone is no output yet"
    );
    let open = harness
        .state
        .outputs
        .open
        .clone()
        .expect("the expression opens next");
    assert_eq!((open.row, open.col), (Row::New, Col::Expression));

    type_into(&mut harness, Row::New, Col::Expression, "dB20(V(out))").unwrap();
    let added = outputs(&harness);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].name, "gain_db");
    assert_eq!(added[0].source_expression, "dB20(V(out))");
    assert_eq!(
        added[0].compatible_analyses,
        SavedOutputCompatibility::AllCompatibleAnalyses
    );
    assert_eq!(added[0].display_intent, SavedOutputDisplayIntent::Plot);
    assert!(added[0].save);
    assert!(harness.state.outputs.adding.is_none());
    assert_eq!(
        harness.state.selected_saved_output.as_deref(),
        Some("gain_db")
    );
}

#[test]
fn a_new_row_with_no_name_is_named_by_its_expression() {
    let mut harness = SimulateTestHost::harness();
    begin_add(&mut harness.cx());
    type_into(&mut harness, Row::New, Col::Name, "").unwrap();
    type_into(&mut harness, Row::New, Col::Expression, "V(out)").unwrap();
    assert_eq!(outputs(&harness)[0].name, "V(out)");
}

/// Let go of the open cell with `text` typed in it, as a click elsewhere
/// does: the page takes the cell, then applies it. Returns the column it
/// was.
fn leave(harness: &mut FeatureHarness<SimulateFeature>, text: &str) -> Col {
    let mut cell = harness.state.outputs.open.take().expect("a cell is open");
    cell.text = text.to_owned();
    let col = cell.col;
    let _ = edit::leave_cell(&mut harness.cx(), cell, false);
    col
}

#[test]
fn an_empty_new_row_goes_when_a_click_lands_elsewhere() {
    let mut harness = SimulateTestHost::harness();
    begin_add(&mut harness.cx());
    assert_eq!(leave(&mut harness, ""), Col::Name);
    assert!(harness.state.outputs.adding.is_none(), "the empty row went");
    assert!(
        harness.state.outputs.open.is_none(),
        "and no cell opened after it"
    );
    assert!(outputs(&harness).is_empty());
}

#[test]
fn enter_on_an_empty_name_still_opens_the_expression() {
    let mut harness = SimulateTestHost::harness();
    begin_add(&mut harness.cx());
    type_into(&mut harness, Row::New, Col::Name, "").unwrap();
    let open = harness
        .state
        .outputs
        .open
        .clone()
        .expect("the expression opens next");
    assert_eq!((open.row, open.col), (Row::New, Col::Expression));
    assert!(harness.state.outputs.adding.is_some(), "the row stays");
}

#[test]
fn a_new_row_left_with_a_name_keeps_it_and_opens_nothing_after_it() {
    let mut harness = SimulateTestHost::harness();
    begin_add(&mut harness.cx());
    assert_eq!(leave(&mut harness, "gain"), Col::Name);
    let adding = harness.state.outputs.adding.clone().expect("the row stays");
    assert_eq!(adding.name, "gain");
    assert!(
        harness.state.outputs.open.is_none(),
        "a click elsewhere opens no next cell"
    );

    // Its empty expression let go keeps the name typed.
    begin_add(&mut harness.cx());
    assert_eq!(
        leave(&mut harness, ""),
        Col::Expression,
        "Add output went on to it"
    );
    assert_eq!(
        harness
            .state
            .outputs
            .adding
            .as_ref()
            .map(|adding| adding.name.as_str()),
        Some("gain")
    );
    assert!(outputs(&harness).is_empty(), "a name alone is no output");
}

#[test]
fn an_empty_new_row_stays_while_the_click_opens_its_other_cell() {
    let mut harness = SimulateTestHost::harness();
    begin_add(&mut harness.cx());
    let cell = harness.state.outputs.open.take().expect("the name opens");
    edit::leave_cell(&mut harness.cx(), cell, true).unwrap();
    assert!(
        harness.state.outputs.adding.is_some(),
        "a click on the row's own expression keeps the row"
    );
}

#[test]
fn name_and_expression_are_edited_in_place_and_an_unreadable_expression_is_refused() {
    let mut harness = SimulateTestHost::harness();
    let id = add(&mut harness, "gain", "dB20(V(out))");
    type_into(&mut harness, Row::Stored(id), Col::Name, "gain_db").unwrap();
    type_into(
        &mut harness,
        Row::Stored(id),
        Col::Expression,
        "dB20(V(out)/V(in))",
    )
    .unwrap();
    let output = outputs(&harness).remove(0);
    assert_eq!(output.name, "gain_db");
    assert_eq!(output.source_expression, "dB20(V(out)/V(in))");

    let before = revision(&harness);
    let refused = type_into(
        &mut harness,
        Row::Stored(id),
        Col::Expression,
        "dB20(V(out)",
    );
    assert!(
        refused.is_err(),
        "an expression the calculator cannot read is refused"
    );
    assert_eq!(outputs(&harness)[0].source_expression, "dB20(V(out)/V(in))");
    assert_eq!(revision(&harness), before, "a refusal changes nothing");
    let held = harness
        .state
        .outputs
        .refused
        .clone()
        .expect("the words are kept");
    assert_eq!(held.text, "dB20(V(out)");
    assert!(!held.reason.is_empty(), "with the reason");
}

#[test]
fn a_name_another_output_has_is_refused() {
    let mut harness = SimulateTestHost::harness();
    add(&mut harness, "vout", "V(out)");
    let id = add(&mut harness, "vin", "V(in)");
    let refused = type_into(&mut harness, Row::Stored(id), Col::Name, "VOUT").unwrap_err();
    assert!(refused.contains("taken"), "{refused}");
}

#[test]
fn signals_picked_on_the_schematic_are_outputs_one_step_each_and_never_twice() {
    let mut harness = SimulateTestHost::harness();
    add(&mut harness, "vout", "V(out)");
    let plan = plan_id(&harness);
    harness.wb.schematic_pick.arm(PickRequest {
        kind: PickKind::Signal,
        owner: PICK_OWNER.to_owned(),
        field: 0,
        label: "new outputs".to_owned(),
        repeat: true,
        return_to: Workspace::Simulate,
    });
    for name in ["V(in)", "I(V1)", "v(OUT)"] {
        assert_eq!(
            harness.wb.schematic_pick.answer(name),
            None,
            "it keeps picking"
        );
    }
    harness.wb.workspace = Workspace::Simulate;
    let before = revision(&harness);
    take_picks(&mut harness.cx(), Some(plan));

    let named: Vec<_> = outputs(&harness)
        .into_iter()
        .map(|output| (output.name, output.source_expression))
        .collect();
    assert_eq!(
        named,
        [
            ("vout".to_owned(), "V(out)".to_owned()),
            ("V(in)".to_owned(), "V(in)".to_owned()),
            ("I(V1)".to_owned(), "I(V1)".to_owned()),
        ],
        "a net adds its voltage and a part its current; a signal already there is not added again"
    );
    assert_eq!(
        revision(&harness),
        before.next().unwrap().next().unwrap(),
        "one step of Undo each"
    );
    assert_eq!(
        harness.state.selected_saved_output.as_deref(),
        Some("vout"),
        "the signal already there is selected"
    );
    assert!(
        harness.wb.schematic_pick.armed().is_none(),
        "back on the page, the pick is over"
    );
}

#[test]
fn ticks_and_analyses_change_every_output_they_are_given_as_one_step() {
    let mut harness = SimulateTestHost::harness();
    let a = add(&mut harness, "vout", "V(out)");
    let b = add(&mut harness, "vin", "V(in)");
    let plan = plan_id(&harness);

    let before = revision(&harness);
    edit::set_ticks(&mut harness.cx(), plan, Col::Plot, &[a, b], false);
    assert!(
        outputs(&harness)
            .iter()
            .all(|output| output.display_intent == SavedOutputDisplayIntent::DataBrowserOnly)
    );
    assert_eq!(
        revision(&harness),
        before.next().unwrap(),
        "one step for both"
    );

    edit::set_ticks(&mut harness.cx(), plan, Col::Save, &[a, b], false);
    assert!(outputs(&harness).iter().all(|output| !output.save));

    let analysis = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .unwrap()
        .instances()[0]
        .id();
    edit::set_analyses(&mut harness.cx(), plan, &[a, b], Some((analysis, true)));
    assert!(outputs(&harness).iter().all(|output| {
        output.compatible_analyses
            == SavedOutputCompatibility::Chosen {
                analyses: vec![analysis],
            }
    }));
    // Taking out the last chosen analysis leaves every analysis.
    edit::set_analyses(&mut harness.cx(), plan, &[a], Some((analysis, false)));
    edit::set_analyses(&mut harness.cx(), plan, &[b], None);
    assert!(outputs(&harness).iter().all(|output| {
        output.compatible_analyses == SavedOutputCompatibility::AllCompatibleAnalyses
    }));
}

#[test]
fn a_limit_typed_in_outputs_is_the_specification_verify_shows_and_clearing_removes_it() {
    let mut harness = SimulateTestHost::harness();
    let id = add(&mut harness, "gain_db", "dB20(V(out))");
    type_into(&mut harness, Row::Stored(id), Col::Limit, "> 60").unwrap();
    let definitions = harness
        .model
        .workspace
        .content
        .plan_data(plan_id(&harness))
        .unwrap()
        .specification_definitions
        .clone();
    assert_eq!(definitions.len(), 1);
    let definition = &definitions[0];
    assert_eq!(definition.output, Some(id));
    assert_eq!(definition.requirement_name, "gain_db");
    assert_eq!(
        definition.comparison,
        SpecificationComparison::Minimum { limit: 60.0 }
    );
    // The same specification Verify edits.
    let verify = crate::workbench::surfaces::verify::specification_edit::plan_definition(
        &harness.model,
        &definition.measurement,
    )
    .expect("Verify finds it");
    assert_eq!(verify.id, definition.id);

    // A bare number keeps the direction it had.
    type_into(&mut harness, Row::Stored(id), Col::Limit, "70").unwrap();
    let limit = |harness: &FeatureHarness<SimulateFeature>| {
        harness
            .model
            .workspace
            .content
            .plan_data(plan_id(harness))
            .unwrap()
            .specification_definitions
            .clone()
    };
    assert_eq!(
        limit(&harness)[0].comparison,
        SpecificationComparison::Minimum { limit: 70.0 }
    );

    type_into(&mut harness, Row::Stored(id), Col::Limit, "").unwrap();
    assert!(limit(&harness).is_empty(), "clearing the limit removes it");
}

#[test]
fn deleting_outputs_takes_their_limits_with_them_in_one_step() {
    let mut harness = SimulateTestHost::harness();
    let a = add(&mut harness, "gain_db", "dB20(V(out))");
    let b = add(&mut harness, "vout", "V(out)");
    type_into(&mut harness, Row::Stored(a), Col::Limit, "> 60").unwrap();
    let before = revision(&harness);
    let plan = plan_id(&harness);
    edit::delete(&mut harness.cx(), plan, &[a]);
    assert_eq!(
        outputs(&harness)
            .iter()
            .map(|output| output.id)
            .collect::<Vec<_>>(),
        vec![b]
    );
    assert!(
        harness
            .model
            .workspace
            .content
            .plan_data(plan_id(&harness))
            .unwrap()
            .specification_definitions
            .is_empty()
    );
    assert_eq!(revision(&harness), before.next().unwrap());
}

#[test]
fn duplicate_copies_under_a_free_name_and_paste_adds_copied_rows() {
    let mut harness = SimulateTestHost::harness();
    let a = add(&mut harness, "vout", "V(out)");
    let plan = plan_id(&harness);
    edit::duplicate(&mut harness.cx(), plan, a);
    let names = outputs(&harness)
        .iter()
        .map(|output| output.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);

    let pasted =
        "\tName\tExpression\tAnalyses\tPlot\tSave\n\tidd\tavg(I(VDD))\tAll\tno\t\u{2713}\n";
    edit::paste_rows(&mut harness.cx(), plan, pasted);
    let idd = outputs(&harness)
        .into_iter()
        .find(|output| output.name == "idd")
        .expect("the pasted row is an output");
    assert_eq!(idd.source_expression, "avg(I(VDD))");
    assert_eq!(
        idd.display_intent,
        SavedOutputDisplayIntent::DataBrowserOnly
    );
    assert!(idd.save);
}

/// What the page's table copied on one frame drawn of it, every row chosen.
fn copied_by_the_table(harness: &mut FeatureHarness<SimulateFeature>) -> String {
    use rspice_ui_kit::raster::HeadlessContext as _;

    let listed = outputs(harness);
    let count = listed.len();
    harness.state.selected_saved_output = Some(listed[0].name.clone());
    let page = &mut harness.state.outputs;
    page.table.select(0, None);
    page.table
        .others
        .extend((1..count).map(|row| crate::ui::widgets::table::Selection {
            row,
            key: None,
            column: None,
        }));
    page.copy_asked = true;
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let output = ctx.run_headless(egui::RawInput::default(), |ui| {
        super::show(ui, &mut harness.cx());
    });
    output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
        .expect("the table copies the chosen rows")
}

/// A copied output carries its ticks, its analyses and its limit into another
/// test, in one step; what that test cannot take is said.
#[test]
fn a_copied_output_keeps_its_ticks_analyses_and_limit_where_it_is_pasted() {
    let first_analysis = |harness: &FeatureHarness<SimulateFeature>| {
        let plan = harness.model.sim_setup.stable_analysis_plan().unwrap();
        (
            plan.instance_list_label(0).expect("a name"),
            plan.instances()[0].id(),
        )
    };
    let limits = |harness: &FeatureHarness<SimulateFeature>| {
        harness
            .model
            .workspace
            .content
            .plan_data(plan_id(harness))
            .unwrap()
            .specification_definitions
            .clone()
    };
    let named = |harness: &FeatureHarness<SimulateFeature>, name: &str| {
        outputs(harness)
            .into_iter()
            .find(|output| output.name == name)
            .unwrap_or_else(|| panic!("no output {name}"))
    };
    let mut source = SimulateTestHost::harness();
    let gain = add(&mut source, "gain_db", "dB20(V(out))");
    let input = add(&mut source, "vin", "V(in)");
    let plan = plan_id(&source);
    type_into(&mut source, Row::Stored(gain), Col::Limit, "> 60.12345").unwrap();
    let (analysis, id) = first_analysis(&source);
    edit::set_analyses(&mut source.cx(), plan, &[gain], Some((id, true)));
    edit::set_ticks(&mut source.cx(), plan, Col::Plot, &[gain], false);
    edit::set_ticks(&mut source.cx(), plan, Col::Save, &[input], false);
    let copied = copied_by_the_table(&mut source);

    let mut other = SimulateTestHost::harness();
    let plan = plan_id(&other);
    let before = revision(&other);
    edit::paste_rows(&mut other.cx(), plan, &copied);
    assert_eq!(revision(&other), before.next().unwrap(), "one step");
    let pasted = named(&other, "gain_db");
    assert_eq!(
        (pasted.display_intent, pasted.save),
        (SavedOutputDisplayIntent::DataBrowserOnly, true),
        "{copied}"
    );
    assert_eq!(
        pasted.compatible_analyses,
        SavedOutputCompatibility::only(first_analysis(&other).1)
    );
    let [limit] = limits(&other).try_into().expect("one limit");
    assert_eq!(limit.output, Some(pasted.id));
    assert_eq!(
        limit.comparison,
        SpecificationComparison::Minimum { limit: 60.12345 }
    );
    let pasted = named(&other, "vin");
    assert_eq!(
        (pasted.display_intent, pasted.save),
        (SavedOutputDisplayIntent::Plot, false)
    );
    assert_eq!(
        pasted.compatible_analyses,
        SavedOutputCompatibility::AllCompatibleAnalyses
    );

    let mut bare = SimulateTestHost::harness();
    let plan = plan_id(&bare);
    let elsewhere = copied
        .replace(&analysis, "Another analysis")
        .replace("\tno\t", "\t\t");
    edit::paste_rows(&mut bare.cx(), plan, &elsewhere);
    let pasted = named(&bare, "gain_db");
    assert_eq!(
        pasted.compatible_analyses,
        SavedOutputCompatibility::AllCompatibleAnalyses
    );
    let new = SavedOutput::new(
        "new".to_owned(),
        "V(out)".to_owned(),
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .unwrap();
    assert_eq!(
        (pasted.display_intent, pasted.save),
        (new.display_intent, new.save),
        "an empty field is not given"
    );
    assert!(
        bare.model.log_buffer.entries().any(|entry| entry
            .message
            .contains("gain_db is read from every analysis")),
        "what the test could not take is said"
    );

    let mut unread = SimulateTestHost::harness();
    let plan = plan_id(&unread);
    let of_none = copied.replace(&analysis, NO_ANALYSIS);
    edit::paste_rows(&mut unread.cx(), plan, &of_none);
    assert_eq!(
        named(&unread, "gain_db").compatible_analyses,
        SavedOutputCompatibility::Chosen {
            analyses: Vec::new()
        },
        "an output read from no analysis stays so"
    );
    assert!(
        !unread
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.contains("gain_db is")),
        "and nothing of it was left out"
    );
}

/// An analysis may hold a comma in its name.
#[test]
fn pasted_analyses_are_read_by_the_names_the_test_has() {
    let held = ["Slow, hot", "Slow", "AC 1"]
        .map(|name| (name.to_owned(), crate::product::AnalysisInstanceId::new()));
    let (found, missing) = edit::analyses_named("Slow, hot, AC 1, Noise, Slow", &held);
    assert_eq!(found, [held[0].1, held[2].1, held[1].1]);
    assert_eq!(missing, ["Noise"]);
}

#[test]
fn the_save_menu_choices_are_the_tests_and_each_is_one_step() {
    let mut harness = SimulateTestHost::harness();
    let default = harness.model.sim_setup.save_policy;
    assert_eq!(default.output_selection_mode, OutputSelectionMode::SaveAll);
    assert!(default.live_streaming_enabled, "plot while running is on");
    assert!(
        default.retain_failure_diagnostics,
        "failed runs keep waveforms"
    );

    harness.runs.preflight.report = Some(crate::state::PreflightReport::retained_for_test(
        harness.model.workspace.content.project.revision().get(),
    ));
    let before = revision(&harness);
    edit::apply_save_choice(
        &mut harness.cx(),
        SaveChoice::Mode(OutputSelectionMode::ExplicitOnly),
    );
    assert_eq!(
        harness.model.sim_setup.save_policy.output_selection_mode,
        OutputSelectionMode::ExplicitOnly
    );
    assert_ne!(revision(&harness), before);
    assert!(
        harness.runs.preflight.report.is_none(),
        "the check is stale"
    );

    edit::apply_save_choice(&mut harness.cx(), SaveChoice::PlotWhileRunning(false));
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::KeepFailedWaveforms(false));
    let policy = harness.model.sim_setup.save_policy;
    assert!(!policy.live_streaming_enabled);
    assert!(!policy.retain_failure_diagnostics);
}

/// The Save panel's Digital signals and Digital depth choose what a run
/// records inside an HDL design, as the test's own choice: its ports, as
/// with nothing chosen, or every signal, to a depth or at every level.
#[test]
fn what_a_run_records_inside_an_hdl_design_is_the_tests_choice() {
    use rspice_simulation_contract::output_policy::HdlSignals;
    let mut harness = SimulateTestHost::harness();
    assert_eq!(
        harness.model.sim_setup.save_policy.hdl_signals,
        HdlSignals::Ports
    );
    let before = revision(&harness);
    let two = HdlSignals::Every {
        depth: std::num::NonZeroU32::new(2),
    };
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::HdlSignals(two));
    assert_eq!(harness.model.sim_setup.save_policy.hdl_signals, two);
    assert_ne!(revision(&harness), before);
    edit::apply_save_choice(
        &mut harness.cx(),
        SaveChoice::HdlSignals(HdlSignals::Every { depth: None }),
    );
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::HdlSignals(HdlSignals::Ports));
    assert_eq!(
        harness.model.sim_setup.save_policy.hdl_signals,
        HdlSignals::Ports
    );
}

/// The Save panel's Storage section sets what this project keeps of its
/// runs: a count and a cap typed are the project's own, emptied they follow
/// Preferences again, and Restore defaults returns both to Preferences.
#[test]
fn the_storage_section_sets_the_projects_own_figures_and_empty_follows_preferences() {
    use super::save_panel::runs_kept_choice;
    assert_eq!(runs_kept_choice("7"), SaveChoice::RunsKept(Some(7)));
    assert_eq!(runs_kept_choice(""), SaveChoice::RunsKept(None));
    assert!(matches!(
        runs_kept_choice("0"),
        SaveChoice::UnreadableNumber(_)
    ));

    let mut harness = SimulateTestHost::harness();
    harness
        .model
        .preferences
        .set_scalar(
            rspice_app_state::workbench::preferences::ScalarPreference::DiskPerRunMib,
            64,
        )
        .expect("64 MiB is inside the preference domain");
    let retention = |harness: &FeatureHarness<SimulateFeature>| {
        let retention = harness.model.run_retention();
        (retention.runs_kept, retention.disk_per_run_bytes)
    };
    assert_eq!(retention(&harness), (20, Some(64 << 20)), "Preferences'");
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::RunsKept(Some(7)));
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::DiskPerRun(Some(500 << 20)));
    assert_eq!(
        retention(&harness),
        (7, Some(500 << 20)),
        "the project's own"
    );
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::DiskPerRun(None));
    assert_eq!(
        retention(&harness),
        (7, Some(64 << 20)),
        "emptied, Preferences' cap"
    );
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::DiskPerRun(Some(1 << 30)));
    edit::apply_save_choice(&mut harness.cx(), SaveChoice::RestoreDefaults);
    assert_eq!(
        retention(&harness),
        (20, Some(64 << 20)),
        "restored, Preferences' both"
    );
    let retained = &harness.model.simulation.retained;
    assert_eq!(
        (retained.retained_dataset_limit, retained.disk_per_run_bytes),
        (None, None)
    );
}
