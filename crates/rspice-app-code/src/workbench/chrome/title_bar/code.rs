//! The title bar's Netlist cell: the document the workspace shows.

use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_state::workbench::app_state::model::Model;

use crate::workbench::MessageCatalog;
use crate::workbench::documents::netlist_document::NetlistDocumentState;

/// The Netlist workspace's title cell: the document in front, named as the
/// outline names it.
pub fn code_title_cell(
    model: &Model,
    netlist: &NetlistDocumentState,
    runs: &RunsState,
    messages: MessageCatalog,
) -> String {
    crate::workbench::docks::navigator::netlist::active_netlist_artifact_name(
        model, netlist, runs, messages,
    )
}
