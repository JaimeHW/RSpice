//! What stands around the page in front: the side panels, the dock and how far
//! every list is scrolled. The window of a follower has it the same way.

use std::collections::BTreeSet;

use egui::Context;
use rspice_app_design::workbench::design::navigator::lists::NavigatorList;
use rspice_app_design::workbench::slots::design::DesignPanel;
use rspice_app_results::workbench::docks::navigator::results::{
    ResultsBrowserTab, results_browser_active_tab, show_results_browser_tab,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::navigator_tree::NavigatorTreeNode;
use rspice_app_workbench::workbench::state::{ConsolePage, DesignDockPage, WorkbenchSession};
use rspice_ui_kit::arranged::{Arranged, Spot, arrange, arranged};

use crate::workbench::app_state::AppState;

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub(super) struct Around {
    workspace: Workspace,
    navigator: bool,
    inspector: bool,
    /// The page of the dock at the bottom, while that is open.
    dock: Option<ConsolePage>,
    design_panel: DesignPanel,
    /// The list under the design tree.
    list: NavigatorList,
    /// Design's right dock has the setup of the test in front.
    setup: bool,
    results: ResultsBrowserTab,
    search: String,
    turned: BTreeSet<NavigatorTreeNode>,
    arranged: Arranged,
}

/// A window with more than this around its page is not sent: it would hold up
/// what the others draw.
const LARGE: usize = 64 * 1024;

impl Around {
    /// What stands around the page of this window, for the window of a
    /// follower.
    pub(super) fn sent(state: &AppState, ctx: &Context) -> Option<String> {
        let workbench = &state.workbench;
        let workspace = workbench.workspace;
        let around = Self {
            workspace,
            navigator: workbench.navigator_visible,
            inspector: workbench.inspector_visible,
            dock: open_dock(workbench),
            design_panel: state.design.design_panel,
            list: state.design.navigator.view.list,
            setup: workbench.design_dock_page == DesignDockPage::Setup,
            results: results_browser_active_tab(ctx),
            search: workbench.navigator_filter().to_owned(),
            turned: workbench.navigator_trees.turned(workspace),
            arranged: arranged(ctx),
        };
        serde_json::to_string(&around)
            .ok()
            .filter(|around| around.len() <= LARGE)
    }

    /// Arrange this window like `theirs`, as long as it has the same page in
    /// front. `before` is what theirs was like when this window did so last,
    /// and `spot` what they point at.
    pub(super) fn show(
        state: &mut AppState,
        ctx: &Context,
        theirs: &str,
        before: Option<&str>,
        spot: Option<&Spot>,
    ) {
        let read = |around: &str| {
            (serde_json::from_str::<Self>(around).ok())
                .filter(|around| around.workspace == state.workbench.workspace)
        };
        let Some(theirs) = read(theirs) else {
            return;
        };
        let before = before.and_then(read);
        let offers_plot = state.workbench.offers_plot_page(
            state.platform.project_lifecycle.is_open(),
            (state.model.simulation.retained).has_retained_result_dataset(),
        );
        let workbench = &mut state.workbench;
        // What they have open opens here, and closes when they close it. What
        // only this window had open stays.
        let changed = |open: bool, was: Option<bool>| was.map_or(open, |was| was != open);
        if changed(theirs.navigator, before.as_ref().map(|was| was.navigator)) {
            workbench.navigator_visible = theirs.navigator;
        }
        if changed(theirs.inspector, before.as_ref().map(|was| was.inspector)) {
            workbench.inspector_visible = theirs.inspector;
            workbench.inspector_beside_page = theirs.inspector;
        }
        let dock_changed =
            (before.as_ref()).map_or(theirs.dock.is_some(), |was| was.dock != theirs.dock);
        if dock_changed && open_dock(workbench) != theirs.dock {
            match theirs.dock {
                Some(ConsolePage::Plot) if !offers_plot => {}
                Some(ConsolePage::Plot) => workbench.show_plot_page(),
                Some(page) => {
                    workbench.open_console();
                    workbench.console_page = page;
                }
                None => {
                    workbench.console_visible = false;
                    workbench.console_maximized = false;
                }
            }
        }
        match theirs.workspace {
            Workspace::Design => {
                state.design.design_panel = theirs.design_panel;
                state.design.navigator.view.list = theirs.list;
                workbench.design_dock_page = if theirs.setup {
                    DesignDockPage::Setup
                } else {
                    DesignDockPage::Inspector
                };
            }
            Workspace::Results => show_results_browser_tab(ctx, theirs.results),
            _ => {}
        }
        if workbench.navigator_filter() != theirs.search {
            workbench.set_navigator_filter(theirs.search);
        }
        (workbench.navigator_trees).turn(theirs.workspace, theirs.turned);
        for (list, offset) in arrange(ctx, &theirs.arranged, spot) {
            if state.simulate.simulation_surface_list == Some(list) {
                state.simulate.simulation_surface_scroll_y = offset.y;
            }
        }
    }
}

fn open_dock(workbench: &WorkbenchSession) -> Option<ConsolePage> {
    (workbench.console_visible || workbench.console_maximized).then_some(workbench.console_page)
}
