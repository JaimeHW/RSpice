//! Destructive review before a plan removal that orphans something.
//!
//! Four registries share one review, and each has to answer the same three
//! questions: a removal with dependents stops and leaves the record standing
//! when the reader cancels, a confirmed removal commits with the same receipt
//! the immediate route writes, and a removal that orphans nothing never opens a
//! modal at all. These press the actual Remove control rather than calling the
//! handler, because "which route commits a plan mutation" is exactly what was
//! wrong: three of the four committed on the first click.
//!
//! The analysis registry answers a fourth question the other three do not. Its
//! dependents are the one case the plan's own transaction *refuses*, so a
//! review staged on them could only ever be confirmed into a refusal notice —
//! that arm states the refusal instead, and only the retained-results arm is
//! still a question.

use crate::workbench::simulate::test_host::SimulateTestHost;

// ---------------------------------------------------------------- variables

// ------------------------------------------------------------------ outputs

// ------------------------------------------------------- analysis regression

/// Retained results, and nothing bound to it: still reviewed, still committed.
///
/// This is the arm where the confirmation is a real question. The removal will
/// succeed, and what it costs is the attribution of datasets that stay in the
/// project either way — so the reader decides, and the answer is applied on the
/// surface's next frame rather than by the modal.
#[test]
fn a_removal_costing_only_retained_runs_still_stages_and_commits() {
    use super::super::lifecycle::{apply_confirmed_analysis_removal, remove_analysis_instance};
    use crate::product::{ContentDigest, ObjectRevision};
    use crate::simulation::plan::AnalysisKind;
    use crate::state::{AnalysisResult, AnalysisResultProvenance, AnalysisType, SimulationRun};

    let mut harness = SimulateTestHost::harness();
    let ac = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan")
        .insert(AnalysisKind::Ac)
        .expect("AC inserts")
        .0;
    let mut run = SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC").with_provenance(
            AnalysisResultProvenance::new(
                ac,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([0x5a; 32]),
                Vec::new(),
            )
            .expect("test provenance is valid"),
        ),
    );
    harness.model.simulation.retained.runs = vec![run].into();

    remove_analysis_instance(&mut harness.cx(), ac);
    assert_eq!(
        harness.state.plan_removal_review.target,
        Some(crate::workbench::app::PlanRemovalTarget::Analyses(vec![ac])),
        "a removal that orphans retained results must still be reviewed"
    );
    assert!(
        harness.state.plan_removal_refusal.analysis.is_none(),
        "a removal the plan will perform is a question, not a refusal"
    );
    let stated: Vec<(String, String)> = harness
        .state
        .plan_removal_review
        .consequences
        .iter()
        .map(|consequence| (consequence.fact.clone(), consequence.value.clone()))
        .collect();
    assert_eq!(
        stated,
        vec![
            (
                "Retained runs holding its results".to_owned(),
                "1".to_owned()
            ),
            ("Analyses bound to it".to_owned(), "none".to_owned()),
            ("Outputs chosen for it".to_owned(), "none".to_owned()),
            ("Specifications that read it".to_owned(), "none".to_owned()),
            ("Reference tolerances in it".to_owned(), "none".to_owned()),
        ],
        "the review states what removal costs and what it does not"
    );
    assert!(
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("stable plan")
            .instance(ac)
            .is_some(),
        "staging a review must not remove the analysis"
    );

    harness.state.plan_removal_review.confirmed = true;
    apply_confirmed_analysis_removal(&mut harness.cx());
    assert!(
        harness.state.plan_removal_review.target.is_none(),
        "the review must close once its answer has been applied"
    );
    assert!(
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("stable plan")
            .instance(ac)
            .is_none(),
        "the confirmed removal must reach the plan's own transaction"
    );
    let status = harness.model.analysis_lifecycle_status.message().to_owned();
    assert!(
        status.ends_with(": removed"),
        "the commit must leave the line the immediate route writes, got: {status}"
    );
    apply_confirmed_analysis_removal(&mut harness.cx());
    assert_eq!(
        harness.model.analysis_lifecycle_status.message().to_owned(),
        status,
        "an answered review must not be applied a second time"
    );
}

/// The outputs, specifications and tolerances that name an analysis let go
/// of it in the step that removes it, and one Undo brings all of it back. An
/// output chosen for it alone stays with none: it never widens to the others.
/// The removal is reviewed first, naming the output.
#[test]
fn a_removed_analysis_is_named_by_nothing_and_one_undo_brings_it_all_back() {
    use super::super::lifecycle::{apply_confirmed_analysis_removal, remove_analysis_instance};
    use crate::simulation::plan::AnalysisKind;
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};

    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let test = plan.id();
    let ac = plan.insert(AnalysisKind::Ac).expect("AC inserts").0;
    let output = SavedOutput::new("gain", "V(out)", SavedOutputCompatibility::only(ac))
        .expect("a valid output");
    harness
        .model
        .workspace
        .content
        .ensure_active_plan_data(test)
        .saved_outputs
        .push(output.clone());

    remove_analysis_instance(&mut harness.cx(), ac);
    let review = &mut harness.state.plan_removal_review;
    let outputs = &review.consequences[2];
    assert_eq!(
        (outputs.fact.as_str(), outputs.value.as_str()),
        ("Outputs chosen for it", "1")
    );
    assert!(
        outputs
            .note
            .as_ref()
            .is_some_and(|(_, note)| note.starts_with("Outputs chosen for it: gain. "))
    );
    review.confirmed = true;
    apply_confirmed_analysis_removal(&mut harness.cx());
    let outputs = |model: &rspice_app_state::workbench::app_state::model::Model| {
        model
            .workspace
            .content
            .plan_data(test)
            .expect("the test's own data")
            .saved_outputs
            .clone()
    };
    let left = outputs(&harness.model);
    assert_eq!(
        left[0].compatible_analyses,
        SavedOutputCompatibility::Chosen {
            analyses: Vec::new()
        }
    );
    assert!(
        left[0].save,
        "saved again once an analysis is chosen for it"
    );
    assert!(
        harness
            .model
            .workspace
            .content
            .naming_absent_analyses(&harness.model.sim_setup)
            .is_empty()
    );

    harness
        .model
        .undo_simulation_setup()
        .expect("the removal is a step")
        .expect("the step is undone");
    assert_eq!(outputs(&harness.model), [output]);
    assert!(
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("stable plan")
            .instance(ac)
            .is_some()
    );
}

/// A selection is asked about once, whichever of it has results, removed
/// together and brought back by one Undo. While an analysis outside it still
/// uses one of them, nothing of it is removed.
#[test]
fn a_selection_of_analyses_is_removed_in_one_question_and_one_step() {
    use super::super::AnalysisAction;
    use super::super::lifecycle::{
        apply_analysis_action, apply_confirmed_analysis_removal, delete_analyses,
    };
    use crate::product::{ContentDigest, ObjectRevision};
    use crate::simulation::plan::AnalysisKind;
    use crate::state::{AnalysisResult, AnalysisResultProvenance, AnalysisType, SimulationRun};

    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let gain = plan.insert(AnalysisKind::Ac).expect("AC inserts").0;
    let noise = plan.insert(AnalysisKind::Noise).expect("Noise inserts").0;
    let spectrum = plan.insert(AnalysisKind::Fft).expect("FFT inserts").0;
    apply_analysis_action(
        &mut harness.cx(),
        spectrum,
        AnalysisAction::RepairDependencies,
    );
    let listed = |harness: &crate::workbench::framework::feature::harness::FeatureHarness<
        crate::workbench::simulate::SimulateFeature,
    >| {
        let plan = harness.model.sim_setup.stable_analysis_plan();
        let instances = plan.expect("stable plan").instances();
        instances.iter().map(|held| held.id()).collect::<Vec<_>>()
    };
    let settling = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("stable plan")
        .instance(spectrum)
        .expect("FFT is in the plan")
        .dependencies()[0]
        .target();
    let mut run = SimulationRun::new(1);
    for (id, source, kind) in [(1, gain, AnalysisType::Ac), (2, noise, AnalysisType::Noise)] {
        let provenance = AnalysisResultProvenance::new(
            source,
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([0x5a; 32]),
            Vec::new(),
        );
        run.add_analysis(
            AnalysisResult::new(id, kind, "kept").with_provenance(provenance.expect("a source")),
        );
    }
    harness.model.simulation.retained.runs = vec![run].into();
    let before = listed(&harness);

    delete_analyses(&mut harness.cx(), &[gain, settling]);
    let refusal = &harness.state.plan_removal_refusal;
    assert_eq!(refusal.analysis, Some(settling));
    assert_eq!(refusal.blockers[0].0, spectrum);
    assert_eq!(listed(&harness), before, "nothing of it is removed");
    harness.state.plan_removal_refusal.close();

    let selection = [gain, noise, settling, spectrum];
    delete_analyses(&mut harness.cx(), &selection);
    assert!(harness.state.plan_removal_refusal.analysis.is_none());
    let review = &mut harness.state.plan_removal_review;
    assert!(review.target.is_some(), "asked about once, for all four");
    assert_eq!(
        (
            review.consequences[0].fact.as_str(),
            review.consequences[0].value.as_str()
        ),
        ("Retained runs holding their results", "1")
    );
    review.confirmed = true;
    assert_eq!(listed(&harness), before, "removed once it is answered");
    apply_confirmed_analysis_removal(&mut harness.cx());
    assert!(
        listed(&harness).iter().all(|id| !selection.contains(id)),
        "all four are removed"
    );
    harness
        .model
        .undo_simulation_setup()
        .expect("the removal is a step")
        .expect("the step is undone");
    assert_eq!(listed(&harness), before, "one Undo brings all four back");
}

/// A removal with nothing behind it still goes on the click that asked.
#[test]
fn an_analysis_with_no_dependents_and_no_results_is_removed_at_once() {
    use super::super::lifecycle::remove_analysis_instance;
    use crate::simulation::plan::AnalysisKind;

    let mut harness = SimulateTestHost::harness();
    let ac = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan")
        .insert(AnalysisKind::Ac)
        .expect("AC inserts")
        .0;

    remove_analysis_instance(&mut harness.cx(), ac);
    assert!(
        harness.state.plan_removal_review.target.is_none()
            && harness.state.plan_removal_refusal.analysis.is_none(),
        "an analysis nothing depends on must not raise a modal"
    );
    assert!(
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("stable plan")
            .instance(ac)
            .is_none(),
        "it must be removed by the action that asked for it"
    );
}
