//! Runtime state of the source documents: their dialogs and the Verilog-A
//! compile and import operations.
//!
//! Source bytes and their persisted revisions belong to `ProjectWorkspace`.
//! This module owns only transient dialog state and asynchronous operation
//! receipts that must never survive a process restart.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use crate::workbench::app::dialogs::veriloga_build_settings::PreprocessingDraft;
use crate::{
    product::{ContentDigest, ProjectId},
    state::{ProjectSourceId, VerilogAPlacementHandoff},
};
use rspice_simulation::project_veriloga::VerilogASourceOperationToken;
#[cfg(test)]
use rspice_simulation::veriloga::PreparedVerilogARuntime;

use std::sync::{Arc, Mutex, OnceLock, mpsc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFileDialogState {
    pub project_id: ProjectId,
    pub bundle_id: ProjectSourceId,
    pub bundle_revision: u64,
    pub closure_digest: ContentDigest,
    pub source_path: String,
    pub importer_path: String,
    pub proposed_path: String,
    pub error: Option<String>,
}

/// What the netlist the project's run builds offered a compile.
#[derive(Debug, Clone, Default)]
pub struct OfferedCells {
    /// The cells the design was compiled against, which its receipt names.
    pub cells: Option<Arc<[rspice_veriloga::ExternalCell]>>,
    /// The min:typ:max selection the design was compiled under, which its
    /// receipt names.
    pub delay_select: rspice_veriloga::canonical_ir::digital::DigitalDelaySelect,
    /// Why the netlist offered no cells: its run would refuse it.
    pub refusal: Option<String>,
}

#[derive(Debug)]
pub struct PendingVerilogACompile {
    /// The module the compile is of.
    pub key: super::VerilogAModuleKey,
    pub token: VerilogASourceOperationToken,
    pub receiver: Arc<Mutex<mpsc::Receiver<VerilogACompileOutcome>>>,
    /// What the project's netlist offered the compile, once it was read.
    pub offered: Arc<OnceLock<OfferedCells>>,
    pub started: web_time::Instant,
    pub cancellation: CompileCancellation,
}

impl PendingVerilogACompile {
    pub fn new(
        key: super::VerilogAModuleKey,
        token: VerilogASourceOperationToken,
        receiver: mpsc::Receiver<VerilogACompileOutcome>,
    ) -> Self {
        Self {
            key,
            token,
            receiver: Arc::new(Mutex::new(receiver)),
            offered: Arc::default(),
            started: web_time::Instant::now(),
            cancellation: CompileCancellation::default(),
        }
    }

    /// The module's name, as a sentence about the compile names it.
    #[must_use]
    pub fn module_name(&self) -> String {
        self.key
            .module
            .clone()
            .unwrap_or_else(|| "the module".to_owned())
    }
}

impl Clone for PendingVerilogACompile {
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
            token: self.token,
            receiver: Arc::clone(&self.receiver),
            offered: Arc::clone(&self.offered),
            started: self.started,
            cancellation: self.cancellation.clone(),
        }
    }
}

pub use rspice_simulation::project_veriloga::compile_service::{
    CompileCancellation, VerilogACompileOutcome,
};

#[derive(Debug, Clone, Default)]
pub struct VerilogAWorkbenchState {
    pub import_requested: bool,
    /// File > Import's form: a read file that becomes cell views of its own.
    pub import_form: Option<VerilogAImportFormState>,
    /// Further roots of the same pick or drop, each opening the form in turn
    /// once the one before it is committed or cancelled.
    pub import_queue: Vec<VerilogAImportFormState>,
    /// Selected source document in the model-project navigator.
    pub selected_file: Option<VerilogAFileSelection>,
    /// A built-in standard header the editor well shows read-only in place of
    /// the selected file. Choosing a file of the bundle returns to editing.
    pub(crate) viewed_header: Option<VerilogAHeaderView>,
    /// Each module's compiles, and the compiles running and waiting.
    pub compiles: super::VerilogACompiles,
    /// Where the open view's cell symbol stands against its interface.
    pub symbol_standing: super::veriloga_interface::VerilogASymbolStanding,
    /// The module the open view compiles, where its source declares none of
    /// that name.
    pub undeclared_module: super::veriloga_interface::VerilogAUndeclaredModule,
    /// Devices New Verilog-A device… created this session, each with the
    /// schematic Place in <schematic> offers it to first.
    pub placement_handoffs: Vec<VerilogAPlacementHandoff>,
    /// The check of the source while it is written, between compiles.
    pub live_check: VerilogALiveCheck,
    /// The last reading of the source in front, which the language services
    /// answer from. An edit keeps it: its places move with the text until
    /// the next reading replaces it.
    pub reading: Option<Arc<super::veriloga_reading::VerilogAReading>>,
    /// The file the editor shows, seen through `reading`, for the revision
    /// it was built for.
    pub(crate) file_reading: Option<Arc<super::veriloga_reading::FileReading>>,
    /// The text of the file the editor shows, by bundle, revision and path.
    pub(crate) shown_text: Option<ShownText>,
    /// What the file the editor shows marks of the other files' findings.
    pub(crate) elsewhere: Option<super::veriloga_reading::ElsewhereFindings>,
    /// What the last reading of the sources kept in files could not read,
    /// said in the Console once.
    pub(crate) unread_files: Vec<String>,
}

/// A file's text as the editor shows it, with the bundle, the bundle's
/// revision and the path it is the text of.
pub(crate) type ShownText = ((crate::state::ProjectSourceId, u64, String), String);

/// The source is checked, short of generating code, once its writer pauses:
/// what the check finds is kept with the module as its findings until the
/// text changes again or is compiled.
#[derive(Debug, Clone, Default)]
pub struct VerilogALiveCheck {
    /// The source as it was last seen changed, and the frame time then.
    pub edited: Option<(VerilogASourceOperationToken, f64)>,
    /// A check on its way, of the source its token names.
    pub running: Option<RunningVerilogACheck>,
    /// A source a check answered without a reading of: it is not read again
    /// until its text changes.
    pub unread: Option<VerilogASourceOperationToken>,
}

#[derive(Debug, Clone)]
pub struct RunningVerilogACheck {
    /// The module it checks.
    pub key: super::VerilogAModuleKey,
    pub token: VerilogASourceOperationToken,
    /// Whether it was asked for findings, beside the reading.
    pub findings: bool,
    /// The text it reads, kept with its reading.
    pub bundle: Arc<crate::state::ProjectSourceBundle>,
    pub receiver:
        Arc<Mutex<mpsc::Receiver<rspice_simulation::project_veriloga::live_check::CheckAnswer>>>,
    /// Stops the check; dropped with the last clone of this check (the
    /// project closed, or the evidence voided), it stops the check too.
    pub cancellation: rspice_simulation::project_veriloga::live_check::CheckCancellation,
}

impl VerilogAWorkbenchState {
    /// The text of `bundle_id` changed: a compile of its old text still
    /// running is stopped, its result being of text that is gone, and the
    /// reader is told so. What earlier compiles found stays with each
    /// module, as of the text it was found in.
    pub fn source_changed(&mut self, bundle_id: crate::state::ProjectSourceId) {
        if let Some(module) = self.compiles.source_changed(bundle_id) {
            self.compiles.discarded_unannounced = Some(module);
        }
        self.live_check = VerilogALiveCheck::default();
    }
}

/// A Verilog-A/AMS root file read for File > Import, with every file its
/// includes reach, that becomes cell views: one per chosen top module, in
/// `library`, all sharing one bundle of the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerilogAImportFormState {
    pub project_id: ProjectId,
    /// The root file, by the path it takes in the bundle.
    pub file_name: String,
    /// Picked HDL files grouped with this root by the initial survey.
    /// A file reached as a header may itself be the intended top.
    pub root_choices: Vec<String>,
    /// A picked compilation profile keeps its ordered roots independent
    /// of the file the selected module's view opens.
    pub unit_profile:
        Option<rspice_simulation::project_veriloga::build_profile::VerilogABuildProfile>,
    /// Every file the import holds, root included, by the path it takes in
    /// the bundle: what was picked or dropped, what was read from the root's
    /// folder, and what Locate supplied.
    pub files: std::collections::BTreeMap<String, String>,
    /// The folder the root was read from, where its includes are looked for.
    pub folder: Option<std::path::PathBuf>,
    /// Live text and the validated snapshot used by the most recent preview.
    /// A pause during typing must never take text out of an editor.
    pub preprocessing: PreprocessingDraft,
    pub preview_preprocessing: Option<PreprocessingDraft>,
    pub module_filter: String,
    pub missing_folder: Option<String>,
    pub survey_pending: bool,
    pub survey_due: Option<std::time::Duration>,
    /// Only unexpected destinations need a preview. Replan after a survey,
    /// selection or catalog change, and always replan at publication.
    pub destination_preview:
        Option<crate::workbench::app::dialogs::library::veriloga_import::ImportDestinations>,
    /// What the root's includes reach, and the top modules it declares.
    pub closure: crate::state::workspace::ImportClosure,
    /// The library the cells go to. Only a writable library is offered.
    pub library: String,
    /// The top modules that get a cell, by name.
    pub chosen: Vec<String>,
    pub error: Option<String>,
    /// The missing file a Locate pick is for, while one is open.
    pub locating: Option<String>,
    /// The folders Locate found missing includes in. They are looked in
    /// after the root's folder, and the source keeps them as its include
    /// folders.
    pub include_folders: Vec<std::path::PathBuf>,
    /// The files among `files` an include folder supplied, which a copy
    /// leaves where they are.
    pub from_folders: std::collections::BTreeSet<String>,
    /// The included files that are there and could not be read, by the path
    /// they are missed under, and why.
    pub unreadable: std::collections::BTreeMap<String, String>,
    /// Whether the root, and each include found beside it, is copied into
    /// the project folder. Only a file outside that folder is offered the
    /// copy.
    pub copy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerilogAFileSelection {
    pub bundle_id: crate::state::ProjectSourceId,
    pub logical_path: String,
}

/// A built-in header open read-only in the Verilog-A editor well.
///
/// It stands in for one file of one bundle: the file selected when it was
/// opened. A different bundle in front of the reader, or a different file
/// selected by anything, and the well shows that file again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerilogAHeaderView {
    pub(crate) bundle_id: crate::state::ProjectSourceId,
    pub(crate) over: String,
    /// The header's canonical identity, `@rspice/stdlib/disciplines.vams`.
    pub(crate) identity: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct SourceEditingState {
    /// Whether the source-document lifecycle dialog is showing. The
    /// transactions below stay independent of it: a file operation opened from
    /// the navigator brings the dialog up around its own review section, and
    /// closing the dialog abandons the draft rather than committing it.
    pub source_document_dialog: bool,
    pub source_file_dialog: Option<SourceFileDialogState>,
    pub language_tools: Option<super::SourceLanguageToolsState>,
    /// Format, Rename and Replace, each one step of the bundle it changed.
    pub(crate) source_edit_history: super::source_edit_history::SourceEditHistory,
    /// Language index retained against the exact closure it was built from,
    /// so the source navigators can run every frame without re-parsing the
    /// bundle on each one.
    pub(crate) source_index_cache: Option<super::SourceIndexCache>,
    /// Where each open source document's caret and selection were last
    /// reported, keyed by the bundle and the logical path inside it. Two cell
    /// views may each own a `model.va`; keying by language and path made them
    /// overwrite one another's place.
    pub source_carets: std::collections::BTreeMap<(ProjectSourceId, String), usize>,
    pub source_selections: std::collections::BTreeMap<(ProjectSourceId, String), (usize, usize)>,
    pub veriloga: VerilogAWorkbenchState,
    /// Directory typed into the include-search-path row of the source
    /// lifecycle dialog, before it is added to the project's ordered chain.
    pub(crate) include_search_draft: String,
    /// Selected entry of that ordered chain. Order is the setting, so one
    /// selection owns move-up, move-down and remove rather than every row
    /// repeating three controls.
    pub(crate) include_search_selected: Option<usize>,
    /// Where each of the Netlist page's retained includes resolved, keyed by
    /// the locator its own card wrote.
    ///
    /// Evidence about one exact resolution rather than a durable property of
    /// the deck: written when the closure is resolved against the host, and
    /// deliberately not persisted, because a project restored elsewhere has
    /// not walked that chain.
    pub include_resolutions:
        std::collections::BTreeMap<String, rspice_core::netlist::IncludeResolution>,
    /// The `.lib` sections each retained include's exact bytes declare, keyed
    /// by the same locator and held against the digest they were read from.
    ///
    /// Derived from the retained bytes rather than from the host file, and
    /// deliberately not persisted, for the same reason as the resolutions
    /// above. It is a cache because enumerating a foundry corner file costs a
    /// library parse and the navigator asks what every row offers on each
    /// frame; the digest is what makes a stale entry unobservable.
    pub(crate) include_lib_sections: std::collections::BTreeMap<
        String,
        (
            crate::product::ContentDigest,
            std::sync::Arc<[rspice_core::library::LibSectionSummary]>,
        ),
    >,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::workbench::app_state::model::compile_project_bundle_receipt;
    // These cover the receipt -> runtime adapter, so they stay with the
    // receipt. What they assert about the runtime itself now comes from
    // the engine layer.
    use rspice_simulation::netlist_preparation::{
        append_project_veriloga_directive, project_veriloga_directive,
    };
    use rspice_simulation::veriloga::PreparedVerilogARuntimeSet;

    fn compiled_runtime(file_name: &str, module_name: &str) -> PreparedVerilogARuntime {
        compiled_runtime_with_alias(file_name, module_name, module_name)
    }

    fn compiled_runtime_with_alias(
        file_name: &str,
        module_name: &str,
        alias: &str,
    ) -> PreparedVerilogARuntime {
        let project_id = crate::product::ProjectId::new();
        let bundle = crate::state::ProjectSourceBundle::try_new(
            crate::state::ProjectSourceOwner::cell_view(crate::state::CellViewRef::new(
                "behavioral",
                module_name,
                "veriloga",
            )),
            file_name,
            format!(
                "module {module_name}(p, n); inout p, n; electrical p, n; analog I(p,n) <+ V(p,n); endmodule\n"
            ),
            [],
            [],
        )
        .unwrap();
        let receipt =
            compile_project_bundle_receipt(project_id, &bundle, Some(module_name)).unwrap();
        receipt
            .compilation
            .prepare_runtime_with_alias(project_id, &bundle, alias)
            .unwrap()
    }

    #[test]
    fn an_edited_bundle_keeps_stable_identity_for_receipt_and_runtime() {
        let project_id = crate::product::ProjectId::new();
        let owner = crate::state::ProjectSourceOwner::cell_view(crate::state::CellViewRef::new(
            "behavioral",
            "stable",
            "veriloga",
        ));
        let mut registry = crate::state::ProjectSourceRegistry::try_from_bundles([
            crate::state::ProjectSourceBundle::try_new(
                owner.clone(),
                "stable.va",
                "module stable(p, n); inout p, n; electrical p, n; endmodule\n",
                [],
                [],
            )
            .unwrap(),
        ])
        .unwrap();
        let stable_id = registry.bundle_for_owner(&owner).unwrap().id();
        registry
            .replace_bundle_file_content(
                stable_id,
                "stable.va",
                "module stable(p, n); inout p, n; electrical p, n; real revision_two; endmodule\n"
                    .to_owned(),
            )
            .unwrap();
        let bundle = registry.bundle_for_owner(&owner).unwrap();
        assert_eq!(bundle.id(), stable_id);
        let receipt = compile_project_bundle_receipt(project_id, bundle, None)
            .expect("edited current bundle compiles");

        let runtime = receipt.compilation.prepare_runtime(project_id, bundle);

        assert!(runtime.is_ok());
        assert_eq!(receipt.compilation.token().bundle_id, stable_id);
    }

    #[test]
    fn project_runtime_directive_is_inserted_before_end_once() {
        let mut deck = "R1 in 0 1k\n.end\n".to_owned();
        append_project_veriloga_directive(&mut deck, "__rspice_project__/p/d/model.va", "owned");
        append_project_veriloga_directive(&mut deck, "__rspice_project__/p/d/model.va", "owned");

        assert_eq!(
            deck,
            "R1 in 0 1k\n.veriloga \"__rspice_project__/p/d/model.va\" owned\n.end\n"
        );
    }

    #[test]
    fn runtime_serialization_preserves_exact_artifacts_and_rejects_tampering() {
        let runtime = compiled_runtime("model.va", "owned");
        let encoded = serde_json::to_vec(&runtime).unwrap();
        let restored: PreparedVerilogARuntime = serde_json::from_slice(&encoded).unwrap();

        assert_eq!(restored, runtime);
        assert!(restored.validate().is_ok());

        // Tamper through the serialized form rather than the field. The
        // payload is private to `rspice_simulation::veriloga` now, and a persisted
        // artifact edited on disk is the case that actually matters.
        // Another base64 letter first: still an artifact's spelling, but not
        // the bytes the digest covers.
        let mut document: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        let artifact = document["artifact"].as_str().unwrap().to_owned();
        let first = if artifact.starts_with('A') { 'B' } else { 'A' };
        document["artifact"] = serde_json::Value::String(format!("{first}{}", &artifact[1..]));
        let tampered: PreparedVerilogARuntime = serde_json::from_value(document).unwrap();
        assert!(tampered.validate().is_err());
    }

    #[test]
    fn directive_alias_is_the_compiled_module_not_the_file_stem() {
        let runtime = compiled_runtime("unrelated_file_name.va", "owned");
        assert_eq!(
            project_veriloga_directive(runtime.source_key(), runtime.module_name()),
            format!(".veriloga \"{}\" owned", runtime.source_key())
        );
    }

    #[test]
    fn runtime_set_is_canonical_and_rejects_key_or_alias_collisions() {
        let first = compiled_runtime_with_alias("first.va", "shared", "rspice_va_first");
        let second = compiled_runtime_with_alias("second.va", "shared", "rspice_va_second");
        let set = PreparedVerilogARuntimeSet::try_new(vec![second.clone(), first.clone()]).unwrap();
        let keys = set
            .device_runtimes()
            .map(PreparedVerilogARuntime::source_key)
            .collect::<Vec<_>>();
        assert!(
            keys.windows(2)
                .all(|pair| { pair[0].to_ascii_lowercase() < pair[1].to_ascii_lowercase() })
        );
        assert!(set.validate().is_ok());

        assert!(PreparedVerilogARuntimeSet::try_new(vec![first.clone(), first]).is_err());
        let alias_collision = compiled_runtime_with_alias("third.va", "other", "rspice_va_second");
        assert!(PreparedVerilogARuntimeSet::try_new(vec![second, alias_collision]).is_err());
    }

    #[test]
    fn runtime_set_round_trip_preserves_every_artifact_and_alias() {
        let runtimes = PreparedVerilogARuntimeSet::try_new(vec![
            compiled_runtime_with_alias("one.va", "one", "rspice_va_one"),
            compiled_runtime_with_alias("two.va", "two", "rspice_va_two"),
        ])
        .unwrap();
        let encoded = serde_json::to_vec(&runtimes).unwrap();
        let restored: PreparedVerilogARuntimeSet = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored, runtimes);
        assert!(restored.validate().is_ok());
    }
}
