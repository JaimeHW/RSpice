//! A printed sheet reads as the sheet does: a table sheet prints the table
//! it shows, in its own words, and a plot prints the figures its card shows.

use super::availability::{app_showing, draw_sheet_and_tessellate};
use crate::feature_tests::hardcopy::resolve_retained_hardcopy_source;
use crate::workbench::AppState;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::quick_result_availability;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
use rspice_hardcopy::sources::{
    HardcopySemanticDocument, LaidSummary, ResolvedHardcopyDocument, SemanticTable,
};
use rspice_hardcopy_contract::HardcopyScope;

/// The active run printed as File > Print takes it from the Results
/// workspace.
pub(super) fn printed(state: &AppState) -> ResolvedHardcopyDocument {
    print_of(state).expect("the sheet prints")
}

/// The same, or why the sheet cannot be printed now.
pub(super) fn print_of(state: &AppState) -> Result<ResolvedHardcopyDocument, String> {
    let dataset_id = state
        .model
        .simulation
        .active_run()
        .expect("an active run")
        .dataset_id;
    let mut shown = state.clone();
    shown.workbench.workspace = Workspace::Results;
    shown
        .workbench
        .documents
        .activate(WorkspaceDocumentId::ResultDataset(dataset_id));
    let source_key = format!(
        "project:{}:result-dataset:{dataset_id}",
        shown.model.workspace.content.project.id().as_uuid()
    );
    resolve_retained_hardcopy_source(&shown, &source_key, HardcopyScope::ActivePlotDocument)
        .map_err(|error| format!("{error:?}"))
}

/// Whether File > Print offers the sheet shown.
fn offered(state: &AppState) -> bool {
    let run = state.model.simulation.active_run().expect("an active run");
    quick_result_availability(&state.model, &*state.results, run).is_available()
}

/// The sheet's tables as a page states them.
fn sheet_tables(state: &AppState) -> Vec<SemanticTable> {
    state
        .results_reads()
        .sheet_print()
        .tables
        .into_iter()
        .map(|(title, (columns, rows))| SemanticTable {
            title,
            columns,
            rows,
        })
        .collect()
}

/// The tables a printed document states, read back off its pages: one that
/// runs on to further pages is one table, its header row on every page.
pub(in crate::feature_tests) fn printed_tables(
    document: &HardcopySemanticDocument,
) -> Vec<SemanticTable> {
    let mut tables = Vec::new();
    read_tables(document, &mut tables);
    tables
}

fn read_tables(document: &HardcopySemanticDocument, tables: &mut Vec<SemanticTable>) {
    let page = match document {
        HardcopySemanticDocument::Aggregate(pages) => {
            for child in &pages.children {
                read_tables(&child.document, tables);
            }
            return;
        }
        HardcopySemanticDocument::ResultSummary(page) => page,
        _ => return,
    };
    for item in &page.items {
        match item {
            LaidSummary::Title { .. } => {}
            LaidSummary::TableTitle { text, .. } => tables.push(SemanticTable {
                title: text.clone(),
                columns: Vec::new(),
                rows: Vec::new(),
            }),
            LaidSummary::Row { header, cells, .. } => {
                let words: Vec<String> = cells.iter().map(|cell| cell.lines.join(" ")).collect();
                let table = tables.last_mut().expect("a table stands under its title");
                if !header {
                    table.rows.push(words);
                } else if table.columns.is_empty() {
                    table.columns = words;
                } else {
                    assert_eq!(table.columns, words, "a page repeats another header");
                }
            }
        }
    }
}

/// The sheets that show tables, alone or beside a plot, print those tables
/// in their own words, and Print is offered for each.
#[test]
fn every_sheet_with_a_table_prints_the_table_it_shows() {
    for viewer in [
        ResultViewer::Op,
        ResultViewer::Contribution,
        ResultViewer::TransferFunction,
        ResultViewer::PoleZero,
        ResultViewer::Floquet,
        ResultViewer::Optimization,
        ResultViewer::Scatter,
        ResultViewer::BoxViolin,
        ResultViewer::Sweep,
        ResultViewer::NoiseContrib,
        ResultViewer::Events,
    ] {
        let mut app = app_showing(viewer);
        // The candidates of an optimization are listed on the Table page.
        let viewer = match viewer {
            ResultViewer::Optimization => ResultViewer::Table,
            viewer => viewer,
        };
        app.state.results.results.session.viewer = viewer;
        draw_sheet_and_tessellate(&mut app, viewer);
        assert!(offered(&app.state), "{viewer:?} is not offered");
        let shown = sheet_tables(&app.state);
        assert!(!shown.is_empty(), "{viewer:?} states no table");
        let resolved = printed(&app.state);
        let tables = printed_tables(resolved.semantic_document());
        assert_eq!(tables, shown, "{viewer:?}");
        assert!(
            tables.iter().all(|table| !table.rows.is_empty()),
            "{viewer:?}: {tables:?}"
        );
    }
}

/// An Events page lists the events the sheet's search keeps.
#[test]
fn a_printed_events_page_lists_what_the_search_keeps() {
    let mut app = app_showing(ResultViewer::Events);
    app.state.results.results.session.viewer = ResultViewer::Events;
    app.state.results.results.session.event_filter.search = "clk".to_owned();
    draw_sheet_and_tessellate(&mut app, ResultViewer::Events);
    let resolved = printed(&app.state);
    let [events] = &printed_tables(resolved.semantic_document())[..] else {
        panic!("the events print as one table")
    };
    let signal = events.columns.iter().position(|head| head == "Signal");
    let signal = signal.expect("a column of signals");
    assert!(events.rows.len() > 1, "{events:?}");
    assert!(
        events.rows.iter().all(|row| row[signal] == "clk"),
        "{events:?}"
    );
}

/// The Table sheet prints the samples it shows, every one of them in its
/// words, and Print is offered only once the sheet shows them.
#[test]
fn a_printed_table_is_the_table_the_sheet_shows() {
    let mut app = app_showing(ResultViewer::Table);
    app.state.results.results.session.viewer = ResultViewer::Table;
    assert!(
        !offered(&app.state),
        "Print is offered before the sheet shows a table"
    );
    draw_sheet_and_tessellate(&mut app, ResultViewer::Table);
    assert!(offered(&app.state));
    let resolved = printed(&app.state);
    let tables = printed_tables(resolved.semantic_document());
    assert_eq!(tables, sheet_tables(&app.state));
    // Every sample of the run, not the rows a page has room for.
    assert_eq!(tables[0].rows.len(), 64);
}

/// The Network Matrix sheet prints the matrix it shows at its frequency,
/// each coefficient in the sheet's words rather than at full precision.
#[test]
fn a_printed_network_matrix_is_the_matrix_the_sheet_shows() {
    let mut app = app_showing(ResultViewer::NetworkMatrix);
    app.state.results.results.session.viewer = ResultViewer::NetworkMatrix;
    draw_sheet_and_tessellate(&mut app, ResultViewer::NetworkMatrix);
    assert!(offered(&app.state));
    let resolved = printed(&app.state);
    let tables = printed_tables(resolved.semantic_document());
    assert_eq!(tables, sheet_tables(&app.state));
    let [table] = &tables[..] else {
        panic!("a matrix prints as one table: {tables:?}")
    };
    assert!(table.title.contains(" at "), "{}", table.title);
    assert_eq!(table.columns.len(), table.rows.len() + 1);
    assert!(
        table
            .rows
            .iter()
            .flatten()
            .all(|cell| !cell.contains("e-") && !cell.contains("e+")),
        "{:?}",
        table.rows
    );
}

/// A printed Bode, Nyquist or spectrum carries the figures its card shows,
/// in the card's words, on one line under the plot.
#[test]
fn a_printed_plot_carries_the_figures_its_card_shows() {
    for viewer in [ResultViewer::Bode, ResultViewer::Nyquist, ResultViewer::Fft] {
        let mut app = app_showing(viewer);
        app.state.results.results.session.viewer = viewer;
        draw_sheet_and_tessellate(&mut app, viewer);
        // A spectrum is prepared by a job its sheet starts when it opens, and
        // its card reads it on the frame after the job is done.
        let preparing = app
            .simulation_controller
            .transient_post
            .fft_task
            .as_ref()
            .map(|task| task.job.clone());
        if let Some(job) = preparing {
            assert!(
                job.wait(std::time::Duration::from_secs(60)),
                "the spectrum was never prepared"
            );
            draw_sheet_and_tessellate(&mut app, viewer);
        }
        let figures = app.state.results_reads().sheet_print().figures;
        assert!(!figures.is_empty(), "the {viewer:?} card shows no figures");
        let resolved = printed(&app.state);
        let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
            panic!("{viewer:?} prints as a plot")
        };
        let row = plot
            .captions
            .iter()
            .find(|caption| caption.text.starts_with(&figures[0].0))
            .unwrap_or_else(|| panic!("{viewer:?} printed no figures: {:?}", plot.captions));
        for (name, reading) in &figures {
            assert!(
                row.text.contains(name.as_str()) && row.text.contains(reading.as_str()),
                "{viewer:?}: {name} {reading} is not in {:?}",
                row.text
            );
        }
        let foot = plot
            .frames
            .iter()
            .map(|frame| frame.maximum.y_um)
            .max()
            .unwrap_or(0);
        assert!(
            row.position.y_um > foot,
            "{viewer:?} figures stand on the plot"
        );
    }
}
