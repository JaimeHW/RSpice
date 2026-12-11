//! The Simulate workspace's toolbar: what a test is built and checked with,
//! after the document tools. New test lives on the tests rail and Duplicate
//! on a test's row; Run and the run chip are the trailing group's.

use super::SimulateFeature;
use super::commands::SimulateCommand;
use crate::state::command_catalog::CommandKey;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::feature::{ToolbarEntry, ToolbarId, ToolbarTool};

/// The toolbar of a test, while the project runs a test and not its deck.
pub const SIMULATE_TOOLBAR: ToolbarId = ToolbarId::new("simulate.test");

/// Every toolbar the simulate feature registers.
pub(super) const TOOLBARS: &[(ToolbarId, &[ToolbarEntry<SimulateFeature>])] =
    &[(SIMULATE_TOOLBAR, TEST)];

/// A command drawn as a labelled button.
const fn labelled(
    key: CommandKey,
    icon: WorkbenchIcon,
    label: &'static str,
) -> ToolbarEntry<SimulateFeature> {
    ToolbarEntry::Tool(ToolbarTool { key, icon, label })
}

/// Add an analysis to the open test, check the test, and compare it with
/// another, each greyed with its command's reason while it cannot.
const TEST: &[ToolbarEntry<SimulateFeature>] = &[
    labelled(
        SimulateCommand::AddAnalysis.key(),
        WorkbenchIcon::Add,
        "Add analysis\u{2026}",
    ),
    labelled(SimulateCommand::Check.key(), WorkbenchIcon::Check, "Check"),
    labelled(
        SimulateCommand::CompareTest.key(),
        WorkbenchIcon::Compare,
        "Compare with\u{2026}",
    ),
];
