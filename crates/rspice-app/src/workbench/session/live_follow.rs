//! What this window shows, as the others in a live session follow it, and
//! showing here what somebody looks at who is followed.

use egui::containers::panel::PanelState;
use egui::{Context, Ui};
use rspice_app_cloud::workbench::cloud::CloudFeature;
use rspice_app_cloud::workbench::live_session::{
    Followed, OnScreen, Point, Stand, View, selection_of,
};
use rspice_app_design::schematic::view::{part_on_canvas, show_on_canvas};
use rspice_app_models::workbench::surfaces::workspace::PartOnShow;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_state::product::AnalysisInstanceId;
use rspice_app_state::state::stimulus_library::definition::StimulusId;
use rspice_app_state::state::{CellViewRef, SheetId, SimulationPage, VerificationPage, ViewType};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::{document_bar, status_bar};
use rspice_app_workbench::workbench::docks::{self, INSPECTOR_PANEL_ID};
use rspice_app_workbench::workbench::layout::LayoutSpec;
use rspice_app_workbench::workbench::state::WorkspaceDocumentId;
use rspice_app_workbench::workbench::text_editor::virtual_text_editor::{
    queue_top_line, shown_lines,
};
use rspice_design::schematic::selection::Selection;
use rspice_results::result_presentation::ResultViewer;
use rspice_results::visualization_document::PageId;
use rspice_results_ui::presentation::PlotView;
use rspice_results_ui::session::{PlotPresentationKey, ResultViewerState, SavedPlotView};
use rspice_ui_kit::arranged::{Spot, spot};

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::features;

mod around;

use around::Around;

/// A page as it goes to the window of a follower, which has the same project.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
enum Page {
    /// A page of the drawing under a key.
    Sheet(String, Option<SheetId>),
    /// The document of a tab, or what a workspace without tabs shows, and
    /// what is open on it.
    Document(Workspace, Option<WorkspaceDocumentId>, Option<Open>),
    Graph {
        document: Option<WorkspaceDocumentId>,
        page: Option<PageId>,
        viewer: ResultViewer,
        analysis: Option<usize>,
        /// The plots that are not shown whole.
        zoomed: Vec<SavedPlotView>,
    },
}

/// What is open on the page of a workspace.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
enum Open {
    Project(ProjectPage),
    Simulate(SimulationPage, Option<AnalysisInstanceId>),
    Verify(VerificationPage),
    Stimulus(StimulusId),
    /// A part of the Models page, unless nobody else has it.
    Part(Option<PartOnShow>),
}

impl Page {
    fn name(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

impl RSpiceApp {
    /// Meet the live session for this frame, and show what the person looks at
    /// whom this window follows.
    pub(crate) fn meet_live_session(&mut self, ctx: &Context) {
        if self.cloud.live.in_session() {
            self.cloud.live.shows(on_screen(&self.state, ctx));
        }
        self.pump_live_session();
        let (state, live) = (&mut self.state, &mut self.cloud.live);
        let theirs = live.next_view();
        let how = theirs.map(|theirs| show(state, ctx, &theirs));
        if how == Some(Followed::Shown) {
            // The page still has to be drawn, and may arrange itself.
            ctx.request_repaint();
        }
        if let Some((theirs, before)) = live.next_window() {
            let point = live.their_point();
            let spot = point.and_then(|at| serde_json::from_str::<Spot>(&at.document).ok());
            Around::show(state, ctx, &theirs, before.as_deref(), spot.as_ref());
        }
        if live.follows() {
            live.stands(on_screen(state, ctx).stand, how);
        }
    }

    /// Draw over the window that it follows somebody. In a window without a
    /// status bar, who that is stands `above` its lower edge.
    pub(in crate::workbench) fn show_followed(&mut self, ctx: &Context, above: Option<f32>) {
        if self.cloud.live.follows() {
            CloudFeature::show_followed(&mut features::cx(self), ctx, above);
        }
    }

    /// Draw the inspector. While this window follows somebody it is about what
    /// they selected, and pressing in it goes on with that.
    pub(in crate::workbench) fn show_inspector(&mut self, root: &mut Ui, layout: LayoutSpec) {
        let own = self.take_their_selection();
        docks::show_inspector(root, self, layout);
        let Some(own) = own else {
            return;
        };
        let ctx = root.ctx();
        let panel = PanelState::load(ctx, egui::Id::new(INSPECTOR_PANEL_ID));
        let is_pressed = ctx.input(|input| {
            let at = input
                .pointer
                .any_pressed()
                .then(|| input.pointer.latest_pos());
            (at.flatten())
                .is_some_and(|at| panel.is_some_and(|panel| panel.outer_rect.contains(at)))
        });
        if !is_pressed {
            self.state.model.schematic.session.editor.selection = own;
        }
    }

    /// Draw the status bar. While this window follows somebody it is about what
    /// they selected.
    pub(in crate::workbench) fn show_status_bar(&mut self, root: &mut Ui, layout: LayoutSpec) {
        let own = self.take_their_selection();
        status_bar::show(root, self, layout);
        if let Some(own) = own {
            self.state.model.schematic.session.editor.selection = own;
        }
    }

    /// Select what the person who is followed selected on the drawing in front.
    /// This is what was selected here.
    fn take_their_selection(&mut self) -> Option<Selection> {
        let drawing = drawing_in_front(&self.state)?;
        let theirs = self.cloud.live.their_selection(&drawing)?;
        let drawing = &mut self.state.model.schematic;
        let theirs = selection_of(drawing.document(), &theirs);
        Some(std::mem::replace(
            &mut drawing.session.editor.selection,
            theirs,
        ))
    }
}

/// The key of the drawing in front.
fn drawing_in_front(state: &AppState) -> Option<String> {
    let content = &state.model.workspace.content;
    let drawing = matches!(
        content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    );
    (state.workbench.workspace == Workspace::Design && drawing)
        .then(|| content.active_schematic_reference().key())
}

/// What the window shows.
fn on_screen(state: &AppState, ctx: &Context) -> OnScreen {
    let model = &state.model;
    let mut stand = Stand {
        steps: steps(state),
        in_hand: model.schematic.has_pending_operation() || state.simulate.open_draft.is_some(),
        ..Stand::default()
    };
    let mut part = [0.0; 4];
    let (mut says, mut run) = (None, None);
    let page = if let Some(drawing) = drawing_in_front(state) {
        let editor = &model.schematic.session.editor;
        stand.camera = Some((editor.zoom, editor.pan));
        stand.canvas = state.design.canvas_size;
        if let Some(size) = stand.canvas {
            part = part_on_canvas(model, size);
        }
        let page = Page::Sheet(drawing, model.active_sheet_id());
        stand.page = page.name();
        page
    } else {
        let workspace = state.workbench.workspace;
        let front = (document_bar::document_descriptors(state).into_iter())
            .find(|document| document.active);
        let (document, label) = front.map_or((None, None), |document| {
            (Some(document.id), Some(document.label))
        });
        let label = label.unwrap_or_else(|| workspace.label().to_owned());
        if workspace == Workspace::Results {
            let session = &state.results.results.session;
            let shown = model.simulation.active_run();
            run = shown.map(|run| run.run_id);
            says = Some(if shown.is_some() {
                format!("{label} \u{b7} {}", session.viewer.tab_label())
            } else {
                label
            });
            let graph = |zoomed| Page::Graph {
                document: document.clone(),
                page: result_page(session, document.as_ref()),
                viewer: session.viewer,
                analysis: model.simulation.view.active_analysis_idx,
                zoomed,
            };
            stand.page = graph(Vec::new()).name();
            graph(zoomed(state, document.as_ref()))
        } else {
            let editor = state.workbench.active_source_editor;
            let lines = editor.and_then(|editor| shown_lines(ctx, editor.id));
            let (open, name) =
                open(state).map_or((None, None), |(open, name)| (Some(open), Some(name)));
            says = Some(match (name, lines) {
                (Some(name), _) => format!("{} \u{b7} {name}", workspace.label()),
                (None, Some(lines)) => {
                    part[1] = lines.top as f32;
                    format!("{label} \u{b7} line {}", lines.caret + 1)
                }
                (None, None) => label,
            });
            let page = Page::Document(workspace, document, open);
            stand.page = page.name();
            page
        }
    };
    let [x, y, width, height] = part;
    OnScreen {
        view: View {
            document: page.name(),
            x,
            y,
            width,
            height,
        },
        says,
        run,
        pointer: point(state, ctx),
        presses: ctx.input(|input| input.pointer.any_pressed().into()),
        window: Around::sent(state, ctx),
        stand,
    }
}

/// Where the pointer is, unless it is on a drawing.
fn point(state: &AppState, ctx: &Context) -> Option<Point> {
    if state.workbench.workspace == Workspace::Design && state.design.canvas_hover.is_some() {
        return None;
    }
    let at = ctx.input(|input| input.pointer.latest_pos())?;
    let editor = state.workbench.active_source_editor;
    let (spot, at) = spot(ctx, at, editor.map(|editor| editor.id))?;
    Some(Point {
        document: serde_json::to_string(&spot).ok()?,
        x: at.x,
        y: at.y,
        presses: 0,
    })
}

/// What is open on the page in front, and what it is called.
fn open(state: &AppState) -> Option<(Open, String)> {
    let content = &state.model.workspace.content;
    let (open, name) = match state.workbench.workspace {
        Workspace::Project => {
            let page = state.project.project_page;
            (Open::Project(page), page.label().to_owned())
        }
        Workspace::Simulate => {
            let page = state.simulate.simulation_page;
            let analysis = (state.simulate.active_analysis_instance)
                .filter(|_| page == SimulationPage::Analyses);
            (Open::Simulate(page, analysis), page.label().to_owned())
        }
        Workspace::Verify => {
            let page = state.simulate.verification_page;
            (Open::Verify(page), page.label().to_owned())
        }
        Workspace::Stimulus => {
            let name = state.design.selected_stimulus_definition.as_deref()?;
            let stimulus = content.stimulus_library.by_name(name)?;
            (Open::Stimulus(stimulus.id()), name.to_owned())
        }
        Workspace::Models => {
            let (name, part) = state.models.workspace.on_show(&state.model)?;
            (Open::Part(part), name)
        }
        Workspace::Design | Workspace::Results | Workspace::Netlist => return None,
    };
    Some((open, name))
}

/// The next steps of Undo and Redo, which every edit changes.
fn steps(state: &AppState) -> [Option<u64>; 6] {
    let model = &state.model;
    let drawing = model.schematic.history();
    [
        drawing.undo_sequence(),
        drawing.redo_sequence(),
        model.project_undo_sequence(),
        model.project_redo_sequence(),
        model.simulation_setup_undo_sequence(),
        model.simulation_setup_redo_sequence(),
    ]
}

/// The page of a result document with several.
fn result_page(
    session: &ResultViewerState,
    document: Option<&WorkspaceDocumentId>,
) -> Option<PageId> {
    match document? {
        WorkspaceDocumentId::VisualizationDocument(id) => session.persistent_document_page(*id),
        _ => None,
    }
}

/// Whether `plot` belongs to what the results page shows now.
fn is_in_front(document: Option<&WorkspaceDocumentId>, plot: &PlotPresentationKey) -> bool {
    let PlotPresentationKey::Document(id, _) = plot else {
        return true;
    };
    document == Some(&WorkspaceDocumentId::VisualizationDocument(*id))
}

/// The plots in front that are not shown whole.
fn zoomed(state: &AppState, document: Option<&WorkspaceDocumentId>) -> Vec<SavedPlotView> {
    let session = &state.results.results.session;
    let mut zoomed: Vec<_> = (session.views.iter())
        .filter(|((viewer, plot, _), view)| {
            *viewer == session.viewer && view.is_zoomed() && is_in_front(document, plot)
        })
        .map(|(&(viewer, plot, ordinal), view)| SavedPlotView {
            viewer,
            plot,
            ordinal,
            x: view.x,
            y: view.y,
        })
        .collect();
    zoomed.sort_by_cached_key(|plot| format!("{:?}", (plot.plot, plot.ordinal)));
    zoomed
}

/// Show `theirs`, what somebody else has on their screen.
fn show(state: &mut AppState, ctx: &Context, theirs: &View) -> Followed {
    let part = [theirs.x, theirs.y, theirs.width, theirs.height];
    let page = serde_json::from_str(&theirs.document);
    let (Ok(page), true) = (page, part.iter().all(|value| value.is_finite())) else {
        return Followed::NotHere;
    };
    match page {
        Page::Sheet(drawing, sheet) => show_sheet(state, &drawing, sheet, part),
        Page::Document(workspace, document, open) => {
            let was_in_front = state.workbench.workspace == workspace
                && document_bar::active_document_id(state) == document;
            let shown = show_document(state, workspace, document.as_ref());
            // A text that comes to the front is drawn before it is scrolled.
            let editor = state.workbench.active_source_editor;
            if let Some(editor) = editor.filter(|_| was_in_front) {
                queue_top_line(ctx, editor.id, part[1].max(0.0) as usize);
            }
            match open {
                Some(open) if shown == Followed::Shown => show_open(state, open),
                _ => shown,
            }
        }
        Page::Graph {
            document,
            page,
            viewer,
            analysis,
            zoomed,
        } => {
            let shown = show_document(state, Workspace::Results, document.as_ref());
            if shown == Followed::Shown {
                if let Some(analysis) = analysis
                    && state.model.simulation.view.active_analysis_idx != Some(analysis)
                {
                    state.model.simulation.select_analysis(analysis);
                }
                show_graph(state, document.as_ref(), page, viewer, zoomed);
            }
            shown
        }
    }
}

fn show_sheet(
    state: &mut AppState,
    drawing: &str,
    sheet: Option<SheetId>,
    part: [f32; 4],
) -> Followed {
    let view = CellViewRef::from_key(drawing).filter(|view| {
        matches!(
            state.model.cell_view_type(view),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
    });
    let Some(view) = view else {
        return Followed::NotHere;
    };
    let in_front = drawing_in_front(state).as_deref() == Some(drawing)
        && (sheet.is_none() || state.model.active_sheet_id() == sheet);
    if !in_front {
        let (model, workbench) = (&mut state.model, &mut state.workbench);
        let mut navigation = (state.design).navigation_parts(model, workbench, &state.runs);
        if !navigation.show_sheet(&view, sheet) {
            return Followed::Refused;
        }
    }
    let [_, _, width, height] = part;
    if let Some(size) = state.design.canvas_size
        && width > 0.0
        && height > 0.0
    {
        show_on_canvas(&mut state.model, part, size);
    }
    Followed::Shown
}

/// Have `open` open on its page, which is in front.
fn show_open(state: &mut AppState, open: Open) -> Followed {
    match open {
        Open::Project(page) => state.project.project_page = page,
        Open::Verify(page) => state.simulate.verification_page = page,
        Open::Simulate(page, analysis) => {
            state.simulate.simulation_page = page;
            if let Some(analysis) = analysis {
                let plan = state.model.sim_setup.stable_analysis_plan();
                if !plan.is_ok_and(|plan| plan.instance(analysis).is_some()) {
                    return Followed::NotHere;
                }
                state.simulate.active_analysis_instance = Some(analysis);
            }
        }
        Open::Stimulus(stimulus) => {
            let library = &state.model.workspace.content.stimulus_library;
            let Some(name) = library.get(stimulus).map(|held| held.name().to_owned()) else {
                return Followed::NotHere;
            };
            state.commit_pending_stimulus_field();
            state.design.stimulus_browser.select(vec![stimulus]);
            state.design.selected_stimulus_definition = Some(name);
        }
        Open::Part(part) => {
            let workspace = &mut state.models.workspace;
            workspace.show_parts();
            if workspace.editor_shown {
                return Followed::Refused;
            }
            if !part.is_some_and(|part| workspace.show_part(&state.model, &part)) {
                return Followed::NotHere;
            }
        }
    }
    Followed::Shown
}

/// Bring `document` to the front, in its workspace.
fn show_document(
    state: &mut AppState,
    workspace: Workspace,
    document: Option<&WorkspaceDocumentId>,
) -> Followed {
    if let Some(WorkspaceDocumentId::ResultDataset(dataset)) = document
        && (state.model.simulation.retained)
            .run_by_dataset_id(*dataset)
            .is_none()
    {
        return Followed::NotHere;
    }
    if state.workbench.workspace != workspace {
        state.workbench.activate(workspace);
    }
    let Some(document) = document else {
        return Followed::Shown;
    };
    if document_bar::active_document_id(state).as_ref() == Some(document) {
        return Followed::Shown;
    }
    let WorkspaceDocumentId::CellView(view) = document else {
        return if document_bar::activate_document_by_id(state, document) {
            Followed::Shown
        } else {
            Followed::NotHere
        };
    };
    // A symbol or a model of the library, whether its tab is open or not.
    if state.model.cell_view_type(view).is_none() {
        return Followed::NotHere;
    }
    let (model, workbench) = (&mut state.model, &mut state.workbench);
    let mut navigation = (state.design).navigation_parts(model, workbench, &state.runs);
    navigation.open_workspace_view(view.clone());
    if state.model.workspace.content.active_view == *view {
        Followed::Shown
    } else {
        Followed::Refused
    }
}

fn show_graph(
    state: &mut AppState,
    document: Option<&WorkspaceDocumentId>,
    page: Option<PageId>,
    viewer: ResultViewer,
    zoomed: Vec<SavedPlotView>,
) {
    let session = &mut state.results.results.session;
    if let (Some(WorkspaceDocumentId::VisualizationDocument(id)), Some(page)) = (document, page) {
        session.select_persistent_document_page(*id, page);
    }
    session.viewer = viewer;
    session
        .views
        .retain(|(of, plot, _), _| *of != viewer || !is_in_front(document, plot));
    let drawable = |range: Option<(f64, f64)>| {
        range.filter(|(from, to)| from.is_finite() && to.is_finite() && from < to)
    };
    for plot in zoomed {
        if plot.viewer == viewer && is_in_front(document, &plot.plot) {
            let view = PlotView {
                x: drawable(plot.x),
                y: drawable(plot.y),
            };
            (session.views).insert((plot.viewer, plot.plot, plot.ordinal), view);
        }
    }
}
