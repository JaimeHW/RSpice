//! Signal sets: saved, renamed, deleted and applied, and kept with the
//! project rather than the session.

use rspice_results::result_presentation::SourceWaveformPresentationKey;
use rspice_results_ui::selection::ResultBrowserSelectionKey;

use crate::workbench::documents::result_document::view_edits::{self, Step};
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultsTestHost, restore_kept_in_results,
};

use super::super::results_actions::set_result_quantity_ticked;
use super::super::results_sets::{
    apply_signal_set, delete_signal_set, rename_signal_set, save_signal_set,
};
use super::browser::hierarchical_run;

fn key(host: &ResultsTestHost, name: &str) -> ResultBrowserSelectionKey {
    let run = host.model.simulation.active_run().expect("a run");
    ResultBrowserSelectionKey::Waveform(SourceWaveformPresentationKey::new(
        AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]),
        name,
    ))
}

fn plotted(host: &ResultsTestHost) -> Vec<String> {
    let names = host.model.simulation.active_run().expect("a run").analyses[0]
        .waveforms
        .iter()
        .map(|waveform| waveform.name.clone())
        .collect::<Vec<_>>();
    names
        .into_iter()
        .filter(|name| {
            let key = key(host, name);
            crate::workbench::commands::result_navigation::ticked_result_quantities(
                &host.model,
                &host.results.results,
            )
            .contains(&key)
        })
        .collect()
}

#[test]
fn a_signal_set_is_saved_with_the_project_and_reopens_with_it() {
    let mut host = hierarchical_run();
    let keys = [key(&host, "V(out)"), key(&host, "V(x1.a)")];
    let message = save_signal_set(&mut host.results_parts(), "  Probe points ", &keys).unwrap();
    assert_eq!(message, "Saved 2 signals as the set Probe points.");
    assert!(
        save_signal_set(&mut host.results_parts(), "probe POINTS", &keys[..1]).is_ok(),
        "saving under a name in use replaces that set"
    );
    assert_eq!(host.results.results.signal_sets.len(), 1);
    assert_eq!(host.results.results.signal_sets[0].members.len(), 1);
    save_signal_set(&mut host.results_parts(), "Probe points", &keys).unwrap();
    save_signal_set(&mut host.results_parts(), "Spare", &keys[1..]).unwrap();
    assert!(save_signal_set(&mut host.results_parts(), "Empty", &[]).is_err());
    assert_eq!(
        rename_signal_set(&mut host.results_parts(), 1, "probe points"),
        Err("A set named probe points already exists.".to_owned())
    );
    rename_signal_set(&mut host.results_parts(), 1, "Inner node").unwrap();

    // The project saves the sets beside the run.
    let saved = host.results.results.kept_in_results();
    assert_eq!(saved.signal_sets[1].name, "Inner node");
    assert_eq!(saved.signal_sets[0].members[1].name, "V(x1.a)");

    // A project without sets saves none.
    let mut bare = hierarchical_run();
    assert_eq!(bare.results.results.kept_in_results(), Default::default());

    // Reopened, the sets are there and apply to the run.
    bare.model.simulation = host.model.simulation.clone();
    restore_kept_in_results(&mut bare.results_parts(), saved);
    let names = bare
        .results
        .results
        .signal_sets
        .iter()
        .map(|set| set.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Probe points", "Inner node"]);
    let unplot = key(&bare, "V(in)");
    set_result_quantity_ticked(&mut bare.results_parts(), &unplot, true);
    let message = apply_signal_set(&mut bare.results_parts(), 0).unwrap();
    assert_eq!(message, "Plotted the set Probe points: 2 signals.");
    assert_eq!(plotted(&bare), ["V(out)", "V(x1.a)"]);

    delete_signal_set(&mut bare.results_parts(), 0);
    assert_eq!(bare.results.results.signal_sets.len(), 1);
    assert_eq!(bare.results.results.signal_sets[0].name, "Inner node");
}

#[test]
fn a_set_applied_to_a_run_without_some_members_names_them() {
    let mut host = hierarchical_run();
    let keys = [key(&host, "V(out)")];
    save_signal_set(&mut host.results_parts(), "Out", &keys).unwrap();
    host.results.results.signal_sets[0].members.push(
        rspice_results::result_presentation::SignalSetMember {
            analysis: crate::state::AnalysisType::Transient,
            name: "V(gone)".to_owned(),
            artifact: false,
        },
    );
    let message = apply_signal_set(&mut host.results_parts(), 0).unwrap();
    assert_eq!(
        message,
        "Plotted the set Out: 1 signal; this run did not keep V(gone)."
    );
    assert_eq!(plotted(&host), ["V(out)"]);
}

#[test]
fn a_project_file_s_sets_are_repaired_when_it_opens() {
    use rspice_results::result_presentation::{KeptInResults, SignalSet, SignalSetMember};
    let member = |name: &str| SignalSetMember {
        analysis: crate::state::AnalysisType::Transient,
        name: name.to_owned(),
        artifact: false,
    };
    let mut host = hierarchical_run();
    let signal_sets = vec![
        SignalSet {
            name: " A ".to_owned(),
            members: vec![member("V(out)"), member("V(out)")],
        },
        SignalSet {
            name: "a".to_owned(),
            members: vec![member("V(in)")],
        },
        SignalSet {
            name: "   ".to_owned(),
            members: vec![member("V(in)")],
        },
        SignalSet {
            name: "Empty".to_owned(),
            members: Vec::new(),
        },
    ];
    restore_kept_in_results(
        &mut host.results_parts(),
        KeptInResults {
            signal_sets,
            expressions: Vec::new(),
        },
    );
    let sets = &host.results.results.signal_sets;
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].name, "A");
    assert_eq!(sets[0].members, [member("V(out)")]);
}

/// An expression is kept once, under a name of its own, which the reader can
/// change to one an expression can read; it goes with the project as the
/// signal sets do.
#[test]
fn a_kept_expression_is_named_and_saved_with_the_project() {
    let mut host = hierarchical_run();
    let results = &mut host.results.results;
    for text in ["V(in)", "V(out)", "V(out)", "  V(x1.a) "] {
        results.keep_expression(text);
    }
    results.kept_expressions.remove(0);
    results.keep_expression("V(in)");
    let kept = |results: &crate::workbench::documents::result_document::ResultsState| {
        let held = results.kept_in_results().expressions;
        held.into_iter()
            .map(|kept| (kept.name, kept.text))
            .collect::<Vec<_>>()
    };
    let named =
        |pairs: [(&str, &str); 3]| pairs.map(|(name, text)| (name.to_owned(), text.to_owned()));
    assert_eq!(
        kept(results),
        named([("E2", "V(out)"), ("E3", "V(x1.a)"), ("E4", "V(in)")])
    );
    results.rename_kept_expression("E2", " output ").unwrap();
    assert!(results.rename_kept_expression("E3", "OUTPUT").is_err());
    assert!(results.rename_kept_expression("E3", "a b").is_err());

    // One kept from an expression that read another stands by itself. What
    // the calculator holds follows the new name.
    let mut parts = host.results_parts();
    parts.calculator.recall("output - V(x1.a)".to_owned());
    parts.calculator.expression = "output*2".to_owned();
    parts.calculator.read_kept(&parts.results.kept_expressions);
    let twice = parts.calculator.written_out(&parts.model.simulation);
    parts.results.keep_expression(&twice);
    view_edits::rename_kept_expression(&mut parts, "output", "vout").unwrap();
    parts.calculator.read_kept(&parts.results.kept_expressions);
    assert_eq!(parts.results.kept_expressions.pop().unwrap().text, twice);
    assert_eq!(parts.calculator.expression, "vout*2");
    assert_eq!(parts.calculator.history, ["vout - V(x1.a)"]);
    assert_eq!(parts.calculator.written_out(&parts.model.simulation), twice);

    // Undo and Redo take the new name back and give it again, in the
    // calculator too. A name given again unchanged is no step.
    view_edits::rename_kept_expression(&mut parts, "vout", " vout ").unwrap();
    for (direction, name) in [(Step::Undo, "output"), (Step::Redo, "vout")] {
        view_edits::step_shown_view(&mut parts, direction);
        assert_eq!(parts.results.kept_expressions[0].name, name);
        assert_eq!(parts.calculator.expression, format!("{name}*2"));
    }
    assert!(!view_edits::shown_view_can_step(
        parts.results_reads(),
        Step::Redo
    ));

    let saved = host.results.results.kept_in_results();
    let mut reopened = hierarchical_run();
    restore_kept_in_results(&mut reopened.results_parts(), saved);
    assert_eq!(
        kept(&reopened.results.results),
        named([("vout", "V(out)"), ("E3", "V(x1.a)"), ("E4", "V(in)")])
    );
}
