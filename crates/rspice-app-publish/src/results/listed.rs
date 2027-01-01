//! The results of the project as the page's list names them, and the views the
//! author has of each. Nothing here reads a curve, so the signals of a view
//! are filled in once it is read.

use std::collections::HashSet;

use rspice_app_state::state::{AnalysisResult, SimulationRun};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::provenance::AnalysisResultSourceDomain;
use rspice_results::result_presentation::ResultViewer;
use rspice_results::run::SimulationRunLifecycle;
use rspice_results::visualization_document::{PaneId, VisualizationDocument, WorkingViewSource};
use rspice_results_ui::sheet_view::SheetRequest;
use rspice_vocabulary::product::DatasetId;

/// One analysis of one run, or the family of analyses its window draws
/// together.
pub(crate) struct Listed {
    /// The same for the next run of the analysis, and after a restart.
    pub id: String,
    pub name: String,
    pub run: usize,
    /// The analysis that the family is drawn as, by its place in the run.
    pub analysis: usize,
    /// Every analysis the result is made of.
    pub members: Vec<usize>,
    /// Why it cannot go on the page.
    pub refused: Option<String>,
    pub views: Vec<View>,
}

/// One view the author has of a result.
pub(crate) struct View {
    pub id: String,
    pub name: String,
    /// The signals it shows, in the order of its legend.
    pub signals: Vec<String>,
    pub request: SheetRequest,
    pub is_table: bool,
    /// The result can open on it: on the first of these that has something to
    /// show, as the results window does.
    pub is_opening: bool,
    /// It is on the page whichever view the result opens on.
    pub is_wanted: bool,
}

/// Every result, in the order of the tests and of the analyses in them, and
/// the decks' and the imported ones after those. An analysis that ran more
/// than once is the newest run's; an older run is here when a document the
/// author saved draws it.
pub(crate) fn list(model: &Model) -> Vec<Listed> {
    let runs = &model.simulation.retained.runs;
    let order = model.sim_setup.plan_order();
    let mut known = HashSet::new();
    let mut listed: Vec<(usize, Listed)> = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let is_whole =
            run.lifecycle.is_terminal() || run.lifecycle == SimulationRunLifecycle::Imported;
        if !is_whole {
            continue;
        }
        let place = plan_of(run)
            .and_then(|plan| order.iter().position(|id| *id == plan))
            .unwrap_or(order.len());
        for mut result in results_of(run, index) {
            let newest = known.insert(result.id.clone());
            result.views = views(model, run, &result, newest);
            if !newest {
                if result.views.is_empty() {
                    continue;
                }
                result.id = format!("{}@{}", result.id, run.dataset_id);
                result.name = format!("{} \u{b7} {}", result.name, run.name());
            }
            listed.push((place, result));
        }
    }
    listed.sort_by_key(|(place, _)| *place);
    let mut listed: Vec<Listed> = listed.into_iter().map(|(_, result)| result).collect();
    tell_apart(runs, &mut listed);
    listed
}

/// Two results of one name are told apart by the test they belong to, and
/// then by number.
fn tell_apart(runs: &[SimulationRun], listed: &mut [Listed]) {
    let repeated = |listed: &[Listed]| {
        let mut seen = HashSet::new();
        let twice: HashSet<String> = (listed.iter())
            .filter(|result| !seen.insert(result.name.as_str()))
            .map(|result| result.name.clone())
            .collect();
        twice
    };
    let twice = repeated(listed);
    for result in listed.iter_mut() {
        let test = runs[result.run].facts.as_ref().map(|facts| &facts.plan);
        if let Some(test) = test
            && !test.is_empty()
            && twice.contains(&result.name)
        {
            result.name = format!("{test} \u{b7} {}", result.name);
        }
    }
    let twice = repeated(listed);
    let mut numbers = std::collections::HashMap::<String, usize>::new();
    for result in listed.iter_mut() {
        if twice.contains(&result.name) {
            let number = numbers.entry(result.name.clone()).or_default();
            *number += 1;
            if *number > 1 {
                result.name = format!("{} ({number})", result.name);
            }
        }
    }
}

fn plan_of(run: &SimulationRun) -> Option<rspice_vocabulary::product::SimulationPlanId> {
    run.prepared_receipt()
        .and_then(|receipt| receipt.simulation_plan_id())
}

/// The results of `run` with no views yet.
fn results_of(run: &SimulationRun, index: usize) -> Vec<Listed> {
    let mut taken = HashSet::new();
    let mut in_family = HashSet::new();
    let mut results = Vec::new();
    for (place, analysis) in run.analyses.iter().enumerate() {
        if in_family.contains(&place) || states_one_temperature(analysis) {
            continue;
        }
        let family = rspice_results_ui::waves::family_of(&run.analyses, place);
        let is_family = family.is_some();
        let members: Vec<usize> = family.map_or_else(
            || vec![place],
            |family| family.members.iter().map(|(member, _)| *member).collect(),
        );
        in_family.extend(members.iter().copied());
        let host = members.first().copied().unwrap_or(place);
        let base = id(run, &run.analyses[host], host, is_family);
        let id = (1..)
            .map(|number| match number {
                1 => base.clone(),
                number => format!("{base}#{number}"),
            })
            .find(|id| taken.insert(id.clone()))
            .unwrap_or_default();
        let failed = |member: &usize| !run.analyses[*member].success;
        results.push(Listed {
            id,
            name: name(run, &run.analyses[host], is_family),
            run: index,
            analysis: host,
            refused: members
                .iter()
                .all(failed)
                .then(|| why_failed(run).to_owned()),
            members,
            views: Vec::new(),
        });
    }
    results
}

fn why_failed(run: &SimulationRun) -> &'static str {
    match run.lifecycle {
        SimulationRunLifecycle::Aborted => "The run was stopped",
        SimulationRunLifecycle::Interrupted => "The run was interrupted",
        _ => "The run failed",
    }
}

/// A deck's `.temp 50` makes a family of one temperature, which is the run's
/// one temperature and no result of its own.
fn states_one_temperature(analysis: &AnalysisResult) -> bool {
    (analysis.family_metadata.as_ref()).is_some_and(|family| family.states_one_temperature())
}

fn id(run: &SimulationRun, analysis: &AnalysisResult, place: usize, is_family: bool) -> String {
    let kind = analysis.analysis_type.short_label();
    let Some(from) = analysis.provenance() else {
        return match (&analysis.import_source, plan_of(run)) {
            (None, Some(plan)) => format!("result:{plan}:{kind}"),
            _ => format!("import:{}:{place}", run.dataset_id),
        };
    };
    let point = (!is_family)
        .then(|| from.pvt_point())
        .flatten()
        .filter(|point| !point.is_nominal())
        .map(|point| format!("@{}", point.label()))
        .unwrap_or_default();
    match from.source_domain() {
        AnalysisResultSourceDomain::SimulationPlan => {
            // What a run adds to an analysis, an FFT of a transient, is
            // authored by the same analysis.
            format!(
                "result:{}:{kind}{point}",
                from.authored_source_instance_id()
            )
        }
        AnalysisResultSourceDomain::ManualDeck | AnalysisResultSourceDomain::LegacyUnclassified => {
            let deck = run.facts.as_ref().map_or("", |facts| facts.deck.as_str());
            let deck = deck.rsplit(['/', '\\']).next().unwrap_or(deck);
            format!("deck:{deck}:{kind}{point}")
        }
    }
}

/// What the results workspace calls the analysis, its points named where the
/// run solved more than one.
fn name(run: &SimulationRun, analysis: &AnalysisResult, is_family: bool) -> String {
    let label = label(&analysis.data, is_family);
    let point = analysis.provenance().and_then(|from| from.pvt_point());
    let point = (!is_family)
        .then_some(point)
        .flatten()
        .and_then(|point| run.facts.as_ref()?.point_words(point));
    match point {
        Some(point) => format!("{label} \u{b7} {point}"),
        None => label.to_owned(),
    }
}

/// What the results workspace calls the analysis, or the family it belongs to.
pub(crate) fn label<W>(
    analysis: &rspice_results::analysis_result::AnalysisResult<W>,
    is_family: bool,
) -> &str
where
    W: AsRef<rspice_results::waveform::RetainedWaveform>,
{
    let kind = analysis.kind_display_name();
    let label = analysis.label.trim();
    // The label of a member says which one it is, and the family is all.
    let member = analysis.family_member().map(|member| member.label());
    let point = analysis.provenance().and_then(|from| from.pvt_point());
    let label = (member.into_iter())
        .chain(point.map(|point| point.label()))
        .filter(|_| is_family)
        .find_map(|member| label.strip_suffix(&member))
        .map_or(label, |base| base.trim_end_matches([' ', '\u{b7}']));
    if label.is_empty() || label.eq_ignore_ascii_case(analysis.analysis_type.short_label()) {
        kind
    } else {
        label
    }
}

/// The views the author has of `result`: the ones set up beside the run, its
/// first one when none is, and the panes of the documents saved from it.
fn views(model: &Model, run: &SimulationRun, result: &Listed, newest: bool) -> Vec<View> {
    let analysis = &run.analyses[result.analysis];
    let kind = analysis.analysis_type;
    let openings = ResultViewer::default_sheets(kind);
    let mut views = Vec::new();
    if newest {
        let mut wanted = vec![openings[0]];
        match kind {
            AnalysisType::Stb => wanted.push(ResultViewer::Nyquist),
            AnalysisType::SParameter
            | AnalysisType::Hbsp
            | AnalysisType::Psp
            | AnalysisType::Qpsp => wanted.push(ResultViewer::Smith),
            _ => {}
        }
        wanted.extend(set_up(model, run, analysis));
        let mut viewers = openings.to_vec();
        for viewer in &wanted {
            if !viewers.contains(viewer) {
                viewers.push(*viewer);
            }
        }
        views.extend(viewers.into_iter().map(|viewer| View {
            id: viewer.label().to_ascii_lowercase(),
            name: viewer.subject_label(Some(kind)).to_owned(),
            signals: Vec::new(),
            request: SheetRequest::Sheet {
                dataset: run.dataset_id,
                analysis: result.analysis,
                viewer,
            },
            is_table: is_table(viewer),
            is_opening: openings.contains(&viewer),
            is_wanted: wanted.contains(&viewer),
        }));
    }
    for document in &model.workspace.content.visualization_documents {
        if document.working_view().is_some() {
            continue;
        }
        for pane in panes_of(document, run.dataset_id, analysis) {
            views.push(View {
                id: format!("pane:{}:{}", document.id(), pane.0.get()),
                name: pane.1.to_owned(),
                signals: Vec::new(),
                request: SheetRequest::Pane {
                    document: document.id(),
                    pane: pane.0,
                },
                is_table: pane.2,
                is_opening: false,
                is_wanted: true,
            });
        }
    }
    views
}

fn is_table(viewer: ResultViewer) -> bool {
    matches!(
        viewer,
        ResultViewer::Table
            | ResultViewer::Op
            | ResultViewer::Events
            | ResultViewer::Contribution
            | ResultViewer::NetworkMatrix
            | ResultViewer::TransferFunction
    )
}

/// The panes of a saved document that draw this analysis of this run, each
/// with its title and whether it is a table.
fn panes_of<'a>(
    document: &'a VisualizationDocument,
    dataset: DatasetId,
    analysis: &AnalysisResult,
) -> impl Iterator<Item = (PaneId, &'a str, bool)> {
    let authored = analysis.provenance().map(|from| {
        [
            from.authored_source_instance_id(),
            from.source_instance_id(),
        ]
    });
    let title = document.title();
    let panes = document.panes();
    panes
        .iter()
        .filter(|pane| !pane.hidden)
        .filter_map(move |pane| {
            let binding = pane.binding.as_ref()?;
            let mine = binding.dataset.dataset_id == dataset
                && authored.is_some_and(|authored| authored.contains(&binding.analysis_id));
            let name = match pane.title.trim() {
                "" => title,
                title => title,
            };
            let viewer = ResultViewer::from_viewer_document_id(&pane.viewer_id)?;
            mine.then_some((pane.id, name, is_table(viewer)))
        })
}

/// The sheets the author set up for the analysis in the view kept beside its
/// runs, other than by looking at them.
fn set_up(model: &Model, run: &SimulationRun, analysis: &AnalysisResult) -> Vec<ResultViewer> {
    let source = match plan_of(run) {
        Some(plan_id) => WorkingViewSource::Plan { plan_id },
        None => WorkingViewSource::Imported {
            dataset_id: run.dataset_id,
        },
    };
    let documents = &model.workspace.content.visualization_documents;
    let Some(view) = documents
        .iter()
        .find(|document| document.working_view() == Some(source))
    else {
        return Vec::new();
    };
    let Some(authored) = analysis
        .provenance()
        .map(|from| from.authored_source_instance_id())
    else {
        return Vec::new();
    };
    let mut viewers = Vec::new();
    for pane in view.panes() {
        if !(pane.binding.as_ref()).is_some_and(|binding| binding.analysis_id == authored) {
            continue;
        }
        if view.spectrum_settings(pane.id).is_some() {
            viewers.push(ResultViewer::Fft);
        }
        viewers.extend(
            (view.sheet_settings().iter())
                .filter(|held| held.pane_id == pane.id)
                .map(|held| held.setting.sheet()),
        );
    }
    viewers
}
