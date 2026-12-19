//! Where a reported location sends the reader.
//!
//! One resolution path for every route into the Netlist workspace: a Problems
//! row, an inspector action, and the simulation-preflight report all name a
//! location the same way and land the same way. Split from the document
//! module so the routing is one readable unit rather than two functions
//! buried between the document projections.

use std::collections::HashSet;

use rspice_app_runs::workbench::slots::runs::RunsState;

use super::{
    Model, NetlistDocumentState, canonical_root_document_in, open_netlist_dependency_from_root_in,
};
use crate::workbench::MessageId;
use crate::workbench::state::{WorkbenchSession, WorkspaceDocumentId};

/// Open the exact source location owned by a canonical diagnostic. Problems,
/// inspector actions, and future validation reports all route through this
/// function so included-source diagnostics cannot be misrepresented as root
/// buffer lines.
pub fn open_diagnostic_location(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    workbench: &mut WorkbenchSession,
    diagnostic_id: uuid::Uuid,
) -> Result<(), String> {
    let (document, diagnostic, current) = netlist
        .listed_finding(diagnostic_id)
        .map(|(document, diagnostic, current)| (document, diagnostic.clone(), current))
        .ok_or_else(|| workbench.messages().text(MessageId::NetlistFindingGone))?;
    if !current {
        return Err(workbench
            .messages()
            .text(MessageId::NetlistFindingOutOfDate));
    }
    // A finding of a document behind the tab in front brings it to the
    // front first.
    let in_front = document == netlist.front
        || match document {
            super::NetlistTab::Deck(id) => {
                crate::workbench::documents::deck_files::show_deck(model, netlist, id)
            }
            super::NetlistTab::Generated => super::open_generated_primary_in(model, netlist),
            _ => false,
        };
    if !in_front {
        return Err(workbench.messages().text(MessageId::NetlistFindingGone));
    }

    let included_source = diagnostic
        .line
        .is_none()
        .then_some(diagnostic.source_path.as_deref())
        .flatten();
    open_source_location(
        model,
        netlist,
        open_documents,
        runs,
        workbench,
        included_source,
        diagnostic.line.or(diagnostic.source_line),
    )
}

/// Open one source location in the Netlist workspace.
///
/// `included_source`, when present, names a file inside the root document's
/// authenticated include closure; it is resolved through that closure so an
/// included-source location cannot be misrepresented as a root-buffer line,
/// and an unresolvable one refuses rather than landing somewhere plausible.
///
/// Problems rows and the simulation-preflight report both route here. That is
/// the point: a location has to mean the same thing wherever it was reported
/// from, and the preflight report used to have no route to the netlist at all.
pub fn open_source_location(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    workbench: &mut WorkbenchSession,
    included_source: Option<&std::path::Path>,
    line: Option<usize>,
) -> Result<(), String> {
    let root = netlist.front.root_kind();
    if let Some(source_path) = included_source {
        // An include of the open deck is a file, named by its path.
        let dependency_identity = if root == super::NetlistRoot::Deck {
            Ok(source_path.to_string_lossy().into_owned())
        } else {
            canonical_root_document_in(model, netlist, root)
                .and_then(|document| {
                    document.dependencies().iter().find(|dependency| {
                        let locator = dependency.locator();
                        locator
                            .native_origin()
                            .is_some_and(|origin| std::path::Path::new(origin) == source_path)
                            || std::path::Path::new(locator.logical_identity()) == source_path
                            || std::path::Path::new(locator.locator()) == source_path
                    })
                })
                .map(|dependency| dependency.locator().logical_identity().to_owned())
                .ok_or_else(|| {
                    workbench.messages().format(
                        MessageId::NetlistFindingFileGone,
                        &[("file", &source_path.display().to_string())],
                    )
                })
        }?;
        open_netlist_dependency_from_root_in(
            model,
            netlist,
            open_documents,
            runs,
            root,
            &dependency_identity,
            workbench.messages(),
        )?;
    }

    workbench.activate(crate::workbench::state::Workspace::Netlist);
    if let Some(line) = line {
        netlist.cursor_line = line;
        netlist.requested_line = Some(line.saturating_add(1));
    }
    Ok(())
}
