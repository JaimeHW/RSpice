//! The Results workspace's toolbar.

use crate::state::command_catalog::CommandKey;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::results::commands::ResultsCommand;

/// A group of the Results toolbar's commands, drawn as icons and named by
/// the host, with a rule between one group and the next.
type ToolGroup = &'static [(CommandKey, WorkbenchIcon)];

/// The linked A/B cursors.
const LINKED_CURSORS: ToolGroup = &[(
    ResultsCommand::ToggleLinkedCursors.key(),
    WorkbenchIcon::Target,
)];

/// The waveform calculator.
const CALCULATOR: ToolGroup = &[(
    ResultsCommand::WaveformCalculator.key(),
    WorkbenchIcon::Sliders,
)];

/// The dataset's comparison, import, export and print.
const DATASET: ToolGroup = &[
    (
        ResultsCommand::CompareResultDatasets.key(),
        WorkbenchIcon::Compare,
    ),
    (
        ResultsCommand::ImportResultDataset.key(),
        WorkbenchIcon::Folder,
    ),
    (
        ResultsCommand::ExportWaveformsCsv.key(),
        WorkbenchIcon::Export,
    ),
    (ids::PRINT_HARDCOPY, WorkbenchIcon::File),
];

/// The run's specifications, which Verify judges and edits: the one place
/// they are, opened from here under the Verify workspace's own glyph.
const SPECIFICATIONS: ToolGroup = &[(ids::VERIFY_SPECIFICATIONS, WorkbenchIcon::Verify)];

/// The Results toolbar's groups, in the order it lays them out: the linked
/// cursors, the calculator, the dataset's commands, and the specifications.
/// They are the same whichever tab is in front, so the toolbar never moves
/// under the pointer; what a document says of itself is on its own bar.
pub fn offered_tool_groups() -> impl Iterator<Item = ToolGroup> {
    [LINKED_CURSORS, CALCULATOR, DATASET, SPECIFICATIONS].into_iter()
}
