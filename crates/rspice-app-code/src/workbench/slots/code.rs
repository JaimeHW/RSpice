//! The source feature's dialogs, creating a Verilog-A device and editing the
//! open Verilog-A view's build settings, and its netlist and Verilog-A
//! editors' session, with the netlist documents opened and the outline groups
//! collapsed; and what code shows other features.

use crate::workbench::app::dialogs::library::new_veriloga_device::new_veriloga_device_available_in;
use crate::workbench::documents::netlist_document::session::NetlistSession;
use crate::workbench::documents::netlist_document::{NetlistDocumentState, NetlistRoot};
use crate::workbench::documents::source_editing::SourceEditingState;
use crate::workbench::framework::feature::{CodePort, NetlistDocumentKey};
use rspice_app_runs::simulation::{DeckOrigin, ManualDeck};
use rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt;

/// What the source feature keeps open between frames.
#[derive(Debug, Clone, Default)]
pub struct SourceState {
    #[cfg(not(target_arch = "wasm32"))]
    pub queued_files: Option<Box<crate::workbench::documents::deck_files::QueuedFiles>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub save_as_task: Option<Box<crate::workbench::documents::deck_files::save_as::Pending>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub file_save: Option<Box<crate::workbench::documents::deck_files::writes::FileSave>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub deck_drafts: Box<crate::workbench::documents::deck_files::drafts::DeckDrafts>,
    #[cfg(not(target_arch = "wasm32"))]
    pub save_as_form: Option<Box<crate::workbench::documents::deck_files::save_as::SaveAsForm>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub save_as_review: Option<Box<crate::workbench::documents::deck_files::save_as::Review>>,
    /// Save, Don't save or Cancel, asked before unsaved work in the open
    /// deck's files would be left behind, until it is answered and what
    /// follows the answer is done.
    #[cfg(not(target_arch = "wasm32"))]
    pub deck_choice: Option<Box<crate::workbench::documents::deck_files::discard::DeckChoice>>,
    /// Whether to keep files as UTF-8 that hold a character their encoding
    /// cannot, asked before they are saved, exported or run.
    pub utf8_question:
        Option<Box<crate::workbench::documents::deck_files::utf8_question::Utf8Question>>,
    /// The save that waits for the reader to choose which text to keep of a
    /// source file changed on disk, until it goes on or is stopped.
    #[cfg(not(target_arch = "wasm32"))]
    pub held_source_save:
        Option<Box<crate::workbench::documents::source_editing::disk_changes::HeldSave>>,
    /// A file of the open deck being read again from disk to take the
    /// place of its tab's text, until the frame loop takes it in.
    #[cfg(not(target_arch = "wasm32"))]
    pub deck_reread: Option<Box<crate::workbench::documents::deck_files::discard::Reread>>,
    /// New Verilog-A device: a cell whose module the reader writes next.
    pub new_veriloga_device:
        crate::workbench::app::dialogs::library::new_veriloga_device::NewVerilogADeviceFormState,
    /// Build settings: the open Verilog-A view's build profile, as a form.
    pub veriloga_build_settings: Option<crate::workbench::app::VerilogABuildSettingsDraft>,
    /// Netlist editor state (diagnostics, diff pips).
    pub netlist: crate::workbench::documents::netlist_document::NetlistDocumentState,
    /// The Verilog-A editor's revision-bound operation receipts.
    pub source_editing: crate::workbench::documents::source_editing::SourceEditingState,
    /// Netlist secondary documents explicitly opened by the user. Resolved
    /// include closures can contain thousands of files, so availability alone
    /// must never materialize every include as a tab.
    pub netlist_open_documents:
        std::collections::HashSet<crate::workbench::state::WorkspaceDocumentId>,
    /// Netlist outline groups the engineer has collapsed. Collapsed rather
    /// than expanded, so a deck that gains a category discloses it instead of
    /// hiding it behind a preference nobody set.
    pub netlist_outline_collapsed: std::collections::BTreeSet<crate::state::OutlineSectionKind>,
    /// Rename symbol over the deck: the name, the new name and what renaming
    /// to it does.
    pub(crate) deck_rename:
        Option<crate::workbench::documents::netlist_document::references::DeckRename>,
    /// The saves of the deck's files a run or a check made before preparing
    /// it, until the frame loop takes each in.
    pub deck_saves: crate::workbench::documents::deck_files::DeckSaves,
    /// The deck's files being read away from the frame to tell whether
    /// their text changed on disk, until the frame loop takes each answer in.
    pub disk_looks: crate::workbench::documents::deck_files::DiskLooks,
    /// The checks of exported netlists against the models Run reads, made
    /// away from the frame, until the frame loop records what each found.
    pub export_checks: crate::workbench::menu_bar::netlist_actions::ExportModelChecks,
    /// The Generated netlist's build under way, made away from the frame.
    pub generated: crate::workbench::surfaces::netlist::generation::GeneratedBuilds,
}

impl SourceState {
    /// The netlist and code editors' findings, as the diagnostics store
    /// reads them where the editors keep them.
    pub fn diagnostic_sources(
        &self,
    ) -> crate::workbench::app_state::diagnostic_store::SourceCollections<'_> {
        crate::workbench::app_state::diagnostic_store::SourceCollections {
            netlist: self
                .netlist
                .findings_in_front()
                .into_iter()
                .chain(self.netlist.findings_behind())
                .chain(self.netlist.refused_run())
                .collect(),
            veriloga: self.source_editing.veriloga.compiles.listed(),
        }
    }

    /// What the document bar's Netlist tabs read of the feature, beside the
    /// model and the message catalogue.
    pub fn netlist_tabs<'a>(
        &'a self,
        model: &'a rspice_app_state::workbench::app_state::model::Model,
        messages: crate::workbench::MessageCatalog,
    ) -> crate::workbench::chrome::document_bar::code::NetlistTabsReads<'a> {
        crate::workbench::chrome::document_bar::code::NetlistTabsReads {
            model,
            netlist: &self.netlist,
            open_documents: &self.netlist_open_documents,
            building: self.generated.under_way(),
            messages,
        }
    }

    /// The project's decks went back to their accepted list: the netlist
    /// editor's session, its open deck and the tabs it opened belong to the
    /// list that was thrown away, and the project's first deck opens again.
    pub fn on_project_changed(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(save) = self.file_save.take() {
                save.cancel();
            }
            self.queued_files = None;
            self.deck_drafts.discard_owned();
            if let Some(save) = self.save_as_task.take() {
                save.cancel();
            }
            self.save_as_review = None;
            self.save_as_form = None;
            self.deck_choice = None;
            self.held_source_save = None;
            if let Some(reread) = self.deck_reread.take() {
                reread.cancel();
            }
        }
        self.utf8_question = None;
        self.netlist = Default::default();
        self.deck_rename = None;
        self.netlist_open_documents.clear();
    }

    /// What a session keeps of the Netlist workspace, with `generated` the
    /// generated netlist the model holds.
    #[must_use]
    pub fn netlist_session(
        &self,
        generated: Option<crate::state::NetlistDocumentId>,
    ) -> NetlistSession {
        NetlistSession::of(&self.netlist, &self.netlist_open_documents, generated)
    }

    /// Take back what a session kept of the Netlist workspace: the page
    /// reopens it the next time it is shown.
    pub fn restore_netlist_session(&mut self, session: NetlistSession) {
        crate::workbench::documents::netlist_document::session::restore(&mut self.netlist, session);
    }

    /// The deck in front, which a manual run reads.
    pub fn manual_deck(&self) -> Option<ManualDeck<'_>> {
        manual_deck_in(&self.netlist)
    }

    /// The receipt of the project's current Verilog-A compilation.
    pub fn veriloga_compilation(&self) -> Option<&ProjectCompileReceipt> {
        veriloga_compilation_in(&self.source_editing)
    }
}

/// The deck Run runs on the Netlist workspace, which a manual run reads:
/// the deck last brought to the front, while it is open and the plan has
/// not been brought to the front since.
pub fn manual_deck_in(netlist: &NetlistDocumentState) -> Option<ManualDeck<'_>> {
    let deck = netlist.run_deck()?;
    Some(ManualDeck {
        id: deck.id,
        name: deck
            .root
            .path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("deck"),
        text: &deck.root.text,
        origin: match &deck.stored_files {
            Some(files) => DeckOrigin::Stored { files },
            None => DeckOrigin::File(&deck.root.path),
        },
    })
}

/// The receipt of the Verilog-A compile that passed last, as the Verilog-A
/// editor's state holds it.
pub fn veriloga_compilation_in(
    source_editing: &SourceEditingState,
) -> Option<&ProjectCompileReceipt> {
    source_editing
        .veriloga
        .compiles
        .latest_receipt()
        .map(|receipt| &receipt.compilation)
}

impl CodePort for SourceState {
    fn manual_deck(&self) -> Option<ManualDeck<'_>> {
        SourceState::manual_deck(self)
    }

    fn unreadable_run_deck(&self) -> Option<crate::state::DeckId> {
        match self.netlist.run_target() {
            crate::workbench::documents::netlist_tabs::RunTarget::Deck(id)
                if !self.netlist.decks.contains(id) =>
            {
                Some(id)
            }
            _ => None,
        }
    }

    fn netlist_run_deck(&self) -> Option<crate::state::DeckId> {
        match self.netlist.run_target() {
            crate::workbench::documents::netlist_tabs::RunTarget::Deck(id) => Some(id),
            crate::workbench::documents::netlist_tabs::RunTarget::Plan => None,
        }
    }

    fn deck_folder_hint(
        &self,
        model: &crate::workbench::app_state::Model,
        id: crate::state::DeckId,
    ) -> Option<String> {
        crate::workbench::documents::deck_files::deck_folder_hints(model)
            .into_iter()
            .find(|(deck, _)| *deck == id)
            .map(|(_, folder)| folder)
    }

    fn project_run_deck(
        &self,
        model: &crate::workbench::app_state::Model,
    ) -> Option<crate::workbench::framework::feature::ProjectRunDeck> {
        crate::workbench::documents::deck_files::project_run_deck(model, &self.netlist)
    }

    fn shown_netlist_document_key(&self) -> NetlistDocumentKey {
        netlist_document_key(self.netlist.front.root_kind())
    }

    fn veriloga_compilation(&self) -> Option<&ProjectCompileReceipt> {
        SourceState::veriloga_compilation(self)
    }

    fn interface_check_finding(
        &self,
        sources: &crate::state::ProjectSourceRegistry,
        libraries: &crate::state::LibraryManager,
    ) -> Option<(crate::state::CellViewRef, String)> {
        crate::workbench::documents::source_editing::interface_check_finding(
            &self.source_editing.veriloga,
            sources,
            libraries,
        )
    }

    fn new_veriloga_device_available(&self, model: &crate::workbench::app_state::Model) -> bool {
        new_veriloga_device_available_in(model)
    }

    fn read_only_veriloga_well(
        &self,
        ui: &mut egui::Ui,
        id: (&'static str, u64),
        source: &mut String,
        revision: u64,
        messages: crate::workbench::MessageCatalog,
    ) {
        use crate::workbench::documents::source_editing::{
            EditorFindings, SourceEditorLanguage, release_closed_code_editors,
            show_veriloga_document_versioned,
        };

        // One source is read here at a time: the editor of the one read
        // before is let go.
        release_closed_code_editors(ui.ctx(), "read-only-veriloga-well", &[egui::Id::new(id)]);
        show_veriloga_document_versioned(
            ui,
            id,
            source,
            revision,
            SourceEditorLanguage::VerilogA,
            EditorFindings::Outdated,
            None,
            false,
            messages,
            crate::workbench::documents::source_editing::VerilogASourceContext::default(),
        );
    }
}

/// The key a change check compares for `document`: each document its own,
/// so a switch between any two of them is a change.
const fn netlist_document_key(document: NetlistRoot) -> NetlistDocumentKey {
    NetlistDocumentKey::new(match document {
        NetlistRoot::Generated => 0,
        NetlistRoot::Deck => 1,
        NetlistRoot::Comparison => 2,
        NetlistRoot::RunInput => 3,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::documents::netlist_document::NetlistTab;

    /// A run's sealed deck and the generated netlist are different
    /// documents, so the switch between them is a change a reader re-projects
    /// on, as is every other switch.
    #[test]
    fn every_shown_netlist_document_has_its_own_key() {
        let deck = crate::state::DeckId::new();
        let documents = [
            NetlistTab::Generated,
            NetlistTab::Deck(deck),
            NetlistTab::Compare {
                left: crate::workbench::documents::netlist_document::CompareSide::PreviousGenerated(
                    0,
                ),
                right: crate::workbench::documents::netlist_document::CompareSide::Generated,
            },
            NetlistTab::RunInput {
                run: 1,
                point: None,
            },
        ];
        let mut code = SourceState::default();
        let keys = documents.map(|document| {
            code.netlist.set_front(document);
            code.shown_netlist_document_key()
        });
        assert_ne!(keys[0], keys[3], "the generated netlist and a run's deck");
        for (index, key) in keys.iter().enumerate() {
            for other in &keys[index + 1..] {
                assert_ne!(key, other);
            }
        }
    }
}
