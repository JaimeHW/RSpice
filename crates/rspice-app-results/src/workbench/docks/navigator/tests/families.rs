//! The families of a run in the browser: folded after the nominal analyses,
//! opened by the reader or by a query, and read only while they are open.

use rspice_results::provenance::{
    AnalysisResultPvtPoint, AnalysisResultSourceDomain, AnalysisResultTrial, trial_point_name,
};

use super::super::results_catalogue::SIGNALS_CATALOGUED;
use super::browser::{Browser, Node};
use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
use crate::state::{AnalysisResult, AnalysisResultProvenance, AnalysisType, RetainedTrace};
use crate::workbench::documents::result_document::ResultsTestHost;

/// A run of the analyses `kinds` at its nominal point and then in `trials`
/// Monte Carlo trials, two signals in each.
fn monte_carlo(kinds: &[AnalysisType], trials: u64) -> ResultsTestHost {
    run_of(kinds, std::iter::once(None).chain((1..=trials).map(Some)))
}

/// A run of the analyses `kinds` at each of `points`: a trial, or `None` for
/// the nominal point.
fn run_of(kinds: &[AnalysisType], points: impl Iterator<Item = Option<u64>>) -> ResultsTestHost {
    let mut host = ResultsTestHost::default();
    let authored: Vec<_> = kinds.iter().map(|_| AnalysisInstanceId::new()).collect();
    let run = host.model.simulation.start_run();
    for trial in points {
        let point = AnalysisResultPvtPoint::new("", None, 27.0, None, trial.is_none())
            .and_then(|point| point.with_corner(trial.map(|trial| trial_point_name("", trial))))
            .expect("a point")
            .with_trial(trial.map(|number| AnalysisResultTrial { number, seed: 7 }));
        for (kind, authored) in kinds.iter().zip(&authored) {
            let trace = |name: &str| RetainedTrace::new(name, vec![1.0, 2.0], vec![0.0, 1.0], "");
            let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
                AnalysisResultSourceDomain::SimulationPlan,
                AnalysisInstanceId::new(),
                *authored,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([7; 32]),
                Vec::new(),
            )
            .expect("provenance")
            .with_pvt_point(Some(point.clone()));
            run.add_analysis(
                AnalysisResult::new(1, *kind, kind.display_name())
                    .with_waveforms(vec![trace("V(in)"), trace("V(out)")])
                    .with_provenance(provenance),
            );
        }
    }
    host
}

/// The heads on the list, top to bottom, without what each says of its
/// contents.
fn heads(nodes: &[Node]) -> Vec<String> {
    let mut heads: Vec<_> = nodes
        .iter()
        .filter(|node| node.label.ends_with(", expanded") || node.label.ends_with(", collapsed"))
        .collect();
    heads.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
    heads
        .iter()
        .map(|node| node.label.split(',').next().unwrap_or_default().to_owned())
        .collect()
}

fn head<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    nodes
        .iter()
        .find(|node| node.label.starts_with(name))
        .unwrap_or_else(|| panic!("a row {name:?} among {nodes:?}"))
}

fn press(key: egui::Key) -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]
}

/// The trials stand under one row after the nominal analysis. While it is
/// folded none of them is read; a click opens it to a row for each, and the
/// arrow keys fold and open it as they do every other head.
#[test]
fn the_trials_of_a_run_fold_under_one_row_after_the_nominal_analysis() {
    let mut browser = Browser::new(monte_carlo(&[AnalysisType::Transient], 3));
    let read = SIGNALS_CATALOGUED.with(std::cell::Cell::get);
    browser.frame(Vec::new());
    let nodes = browser.frame(Vec::new());
    let nominal = AnalysisType::Transient.display_name();
    assert_eq!(heads(&nodes)[1..], [nominal, "Monte Carlo \u{b7} 3 trials"]);
    assert_eq!(
        SIGNALS_CATALOGUED.with(std::cell::Cell::get) - read,
        2,
        "a folded trial's signals are not read"
    );

    let family = head(&nodes, "Monte Carlo").rect.center();
    let trials = |numbers: &[u32]| {
        numbers
            .iter()
            .map(|trial| format!("{nominal} \u{b7} Trial {trial}"))
            .collect::<Vec<_>>()
    };
    let nodes = browser.click(family);
    assert_eq!(heads(&nodes)[3..], trials(&[1, 2, 3]));

    // Tab reaches the head as it does every other; the arrows then fold it.
    let on_family = |browser: &Browser| {
        let focused = browser.ctx.memory(|memory| memory.focused());
        focused
            .and_then(|id| browser.ctx.read_response(id))
            .is_some_and(|row| row.rect.contains(family))
    };
    for _ in 0..40 {
        if on_family(&browser) {
            break;
        }
        browser.frame(press(egui::Key::Tab));
    }
    assert!(on_family(&browser), "Tab reaches the trials' row");
    browser.frame(press(egui::Key::ArrowLeft));
    let nodes = browser.frame(Vec::new());
    assert_eq!(heads(&nodes).len(), 3, "Left folds it: {nodes:?}");
    browser.frame(press(egui::Key::ArrowRight));
    let nodes = browser.frame(Vec::new());
    assert_eq!(heads(&nodes)[3..], trials(&[1, 2, 3]));
}

/// A trial another page opens Results on is unfolded in the list and brought
/// into view, its signals under it; the reader may fold it again.
#[test]
fn a_trial_opened_from_another_page_is_unfolded_and_in_view() {
    let mut browser = Browser::new(monte_carlo(&[AnalysisType::Transient], 60));
    browser.frame(Vec::new());
    assert_eq!(
        heads(&browser.frame(Vec::new())).len(),
        3,
        "folded at first"
    );

    let host = &mut browser.host;
    assert!(host.model.simulation.select_analysis(50));
    let run = host.model.simulation.active_run().expect("a run");
    host.results.results.show_member_alone(run, 50);
    let in_view = |nodes: &[Node]| {
        let trial = nodes
            .iter()
            .find(|node| node.label.contains("Trial 50") && node.label.ends_with(", expanded"))?;
        Some((
            trial.rect,
            trial.rect.top() > 0.0 && trial.rect.bottom() < 900.0,
        ))
    };
    // The list scrolls there over a few frames.
    let mut seen = None;
    for _ in 0..60 {
        seen = in_view(&browser.frame(Vec::new()));
    }
    let (row, shown) = seen.expect("the trial's row, unfolded");
    assert!(shown, "{row:?}");

    let nodes = browser.click(row.center());
    assert!(in_view(&nodes).is_none(), "folded again: {nodes:?}");
}

/// A query opens the trials to what it finds among them, and leaves them
/// folded where it finds nothing in them; without it they are as the reader
/// left them.
#[test]
fn a_query_opens_the_trials_where_it_finds_something() {
    let mut browser = Browser::new(monte_carlo(&[AnalysisType::Transient], 3));
    browser.frame(Vec::new());
    let mut ask = |query: &str| {
        browser.host.workbench.set_navigator_filter(query);
        browser.frame(Vec::new());
        heads(&browser.frame(Vec::new()))
    };
    let nominal = AnalysisType::Transient.display_name();
    assert_eq!(
        ask("Trial 2")[1..],
        [
            "Monte Carlo \u{b7} 3 trials".to_owned(),
            format!("{nominal} \u{b7} Trial 2")
        ]
    );
    assert!(ask("nothing of the kind").is_empty());
    assert_eq!(ask("").len(), 3);
}

/// A trial that several analyses were solved in is one row with them under
/// it, each by its kind.
#[test]
fn a_trial_of_several_analyses_is_a_row_with_them_under_it() {
    let kinds = [AnalysisType::Transient, AnalysisType::Ac];
    let mut browser = Browser::new(monte_carlo(&kinds, 2));
    browser.frame(Vec::new());
    let nodes = browser.frame(Vec::new());
    assert_eq!(heads(&nodes).len(), 4, "a run, two analyses and the trials");
    let nodes = browser.click(head(&nodes, "Monte Carlo").rect.center());
    assert_eq!(heads(&nodes)[4..], ["Trial 1", "Trial 2"]);
    let nodes = browser.click(head(&nodes, "Trial 1").rect.center());
    let [transient, ac] = kinds.map(|kind| format!("{} \u{b7} Trial 1", kind.display_name()));
    assert_eq!(
        heads(&nodes)[4..],
        ["Trial 1".to_owned(), transient, ac, "Trial 2".to_owned()]
    );
}

/// A run that holds nothing but its trials opens on them, and folds when the
/// reader folds it.
#[test]
fn a_family_that_is_all_a_run_holds_starts_open() {
    let mut browser = Browser::new(run_of(&[AnalysisType::Transient], (1..=3).map(Some)));
    browser.frame(Vec::new());
    let nodes = browser.frame(Vec::new());
    assert_eq!(heads(&nodes).len(), 5, "a run, its trials' row and three");
    let nodes = browser.click(head(&nodes, "Monte Carlo").rect.center());
    assert_eq!(heads(&nodes).len(), 2, "{nodes:?}");
}
