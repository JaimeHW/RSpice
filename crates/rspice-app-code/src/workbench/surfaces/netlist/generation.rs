//! The Generated netlist: the deck Run runs.
//!
//! The page shows the deck File ▸ Export ▸ Netlist writes, which is the
//! test's run deck: built through the test's own design, with its analyses,
//! options, model cards, Verilog-A and measurements. Taking the deck's
//! request netlists the design and makes Run's checks, which a frame
//! affords, so a refusal shows at once. Building it seals the model files,
//! reads every include, and writes the source map and the Verilog-A closure,
//! which a frame does not afford: a [`GeneratedDeckJob`] does that off
//! the frame, and the frame publishes what it answers. A build that fails
//! keeps the last deck and marks it stale rather than publishing partial
//! bytes.
//!
//! The files a build read may change on the disk with nothing changed in the
//! project. They are looked at again, away from the frame, when the reader
//! comes back to the page or the window and before an export, and the deck
//! is built again when one has changed ([`GeneratedBuilds::look_again`]).
//!
//! The page states which of these it is in: nothing to netlist, building,
//! shown, updating, or refused with or without an earlier deck kept, with
//! Run's own words for a refusal and the place it is mended.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex, PoisonError};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{
    CellViewRef, GeneratedArtifact, GeneratedProvenance, GeneratedSourceMapEntry, GenerationInput,
    GenerationRefusal, NetlistDocument, NetlistDocumentId, ProjectSourceBundle, RefusedCause,
};
use crate::workbench::app_state::Model;
use crate::workbench::code::SourceFeature;
use crate::workbench::documents::netlist_document::{NetlistRoot, NetlistTab};
use crate::workbench::framework::feature::Cx;
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_runs::simulation::controller::prepared_run::DesignDeckRequest;
use rspice_simulation::preparation::PreparationError;

/// Rebuild the immutable generated primary whenever any authoritative project
/// input changes. Generation happens into a temporary string; a failed build
/// retains the prior valid artifact and marks it stale instead of publishing
/// partial bytes.
pub(super) fn reconcile_documents(cx: &mut Cx<'_, SourceFeature>) {
    if !cx.state.netlist.active_document_initialized {
        // A deck the session opens with is in front, and Run runs it.
        match cx.state.netlist.decks.first().map(|deck| deck.id) {
            Some(id) => {
                cx.state.netlist.set_front(NetlistTab::Deck(id));
            }
            None => cx.state.netlist.set_front(NetlistTab::Generated),
        }
        cx.state.netlist.active_document_initialized = true;
    }

    if cx.state.netlist.front.include().is_some()
        && !crate::workbench::documents::deck_files::reading_in_front(&cx.state.netlist)
        && crate::workbench::documents::netlist_document::active_dependency_in(
            cx.model,
            &cx.state.netlist,
        )
        .is_none()
        && crate::workbench::documents::netlist_document::active_deck_file_in(&cx.state.netlist)
            .is_none()
    {
        crate::workbench::documents::netlist_document::close_active_dependency_in(
            cx.model,
            &mut cx.state.netlist,
            cx.runs,
        );
        cx.model.record(
            LogSeverity::Warning,
            LogSource::Netlist,
            cx.wb.messages().text(MessageId::NetlistIncludeTabLeft),
        );
    }

    refresh_generated_artifact(cx);

    // The deck or the include in front is its file's text, which the editor
    // edits in place: the buffer follows it, never the other way round. The
    // two share one text and its revision, so a frame compares two numbers;
    // a file that comes to hold the same text at another revision is
    // compared once and shared again.
    if cx.state.netlist.front.shows_deck() {
        if let Some(file) =
            crate::workbench::documents::netlist_document::active_deck_file_in(&cx.state.netlist)
            && file.text.revision() != cx.model.simulation.source.netlist_content.revision()
        {
            let text = file.text.clone();
            let same = text.same_text(&cx.model.simulation.source.netlist_content);
            cx.model.simulation.source.netlist_content = text;
            if !same {
                cx.state
                    .netlist
                    .next_revision(&cx.model.simulation.source.netlist_content);
                cx.model.invalidate_source_evidence();
            }
        }
        return;
    }

    let projected = crate::workbench::documents::netlist_document::active_dependency_in(
        cx.model,
        &cx.state.netlist,
    )
    .and_then(crate::state::DependencyMetadata::source)
    .map(str::to_owned)
    .or_else(|| match cx.state.netlist.front.root_kind() {
        NetlistRoot::Generated => Some(cx.model.netlist_artifacts.generated_source.clone()),
        NetlistRoot::Deck => None,
        NetlistRoot::Comparison => Some(cx.state.netlist.generated_diff_source.clone()),
        NetlistRoot::RunInput => Some(
            crate::workbench::documents::netlist_document::run_snapshot_source_in(
                cx.model,
                &cx.state.netlist,
            ),
        ),
    });
    if let Some(projected) = projected
        && cx.model.simulation.source.netlist_content != projected
    {
        cx.model.simulation.source.netlist_content.set(projected);
        cx.state
            .netlist
            .next_revision(&cx.model.simulation.source.netlist_content);
        cx.model.invalidate_source_evidence();
    }
}

/// Take the reader to the generated netlist of the design as it stands now:
/// the Netlist workspace, with the generated netlist in front.
///
/// The netlist is generated first. Only the Netlist page generates it while it
/// is drawn, so a jump from elsewhere would otherwise arrive at nothing when
/// the page was never opened, or at a netlist older than the design.
pub fn show_generated_netlist(cx: &mut Cx<'_, SourceFeature>) {
    refresh_generated_artifact(cx);
    crate::workbench::documents::netlist_document::show_generated_deck(
        cx.model,
        &mut cx.state.netlist,
        cx.wb,
    );
}

pub fn refresh_generated_artifact(cx: &mut Cx<'_, SourceFeature>) {
    refresh(cx);
    // Why it cannot be built is a problem of the design, stated on Problems
    // as Run states it, where its header's mark goes.
    let facts = cx.runs.slot_facts();
    cx.model.publish_generated_netlist_refusal(facts);
}

fn refresh(cx: &mut Cx<'_, SourceFeature>) {
    let key = match generated_deck_key(cx) {
        Ok(key) => key,
        Err(error) => {
            cx.model.netlist_artifacts.current_generation_input_digest = None;
            cx.model.netlist_artifacts.generation_refusal = Some(GenerationRefusal::Refused {
                input: None,
                causes: vec![error.into()],
            });
            return;
        }
    };
    let authoritative_input_changed = cx
        .model
        .netlist_artifacts
        .current_generation_input_digest
        .is_some_and(|previous| previous != key);
    cx.model.netlist_artifacts.current_generation_input_digest = Some(key);
    if authoritative_input_changed {
        let code = crate::workbench::framework::run_view::RunCodeFacts {
            veriloga_compilation: crate::workbench::slots::veriloga_compilation_in(
                &cx.state.source_editing,
            ),
            manual_deck: None,
        };
        let mut host = crate::workbench::framework::run_view::RunView::new(
            &mut *cx.model,
            &mut *cx.runs,
            &mut *cx.wb,
            &*cx.platform,
            &mut cx.peers,
            code,
            cx.commands,
        );
        rspice_app_runs::workbench::preflight::settle_after_edit(
            &mut host,
            cx.handles.run_controller,
        );
        cx.model.invalidate_source_evidence();
        if let Some(document) = cx.model.netlist_artifacts.generated_document.as_mut() {
            let _ = document.invalidate_validation(document.content_digest());
        }
    }
    // A build that finished for these inputs is published; one for inputs
    // that have moved since is let go.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((built_for, answer)) = cx.state.generated.take_answer()
        && built_for == key
    {
        land(cx, key, answer);
    }
    cx.state.generated.take_look();
    if cx.state.generated.again {
        cx.model.netlist_artifacts.generated_input_digest = None;
    }
    if cx.model.netlist_artifacts.generated_input_digest == Some(key)
        && !cx.model.netlist_artifacts.generated_source.is_empty()
    {
        return;
    }
    // Run's own first check, of the design the test simulates rather than
    // the drawing open in Design.
    if let Some(refusal) = cx.model.plan_root_refusal() {
        cx.state.generated.let_go();
        cx.model.netlist_artifacts.generation_refusal = Some(match refusal {
            crate::state::PlanRootRefusal::NoParts { cell } => {
                let_go_of_generated(cx);
                GenerationRefusal::NothingToNetlist { cell }
            }
            gone @ crate::state::PlanRootRefusal::Gone { .. } => GenerationRefusal::Refused {
                input: Some(key),
                causes: vec![RefusedCause {
                    // The test's design is chosen again where the test is set
                    // up.
                    remedy: Some(crate::state::PreflightRemediation::SimulationPlan {
                        analysis: None,
                    }),
                    ..gone.run_sentence().into()
                }],
            },
        });
        return;
    }
    // This runs every frame the page is shown. Inputs that were refused are
    // refused the same way, and the page still states why; inputs a build
    // is under way for wait for it.
    let refused_before = matches!(
        cx.model.netlist_artifacts.generation_refusal,
        Some(GenerationRefusal::Refused { input: Some(input), .. }) if input == key
    ) && !cx.state.generated.again;
    if refused_before || cx.state.generated.building(key) {
        return;
    }
    cx.state.generated.again = false;
    let build = match next_generated_revision(cx.model, &cx.state.generated)
        .map_err(GeneratedRefusal::Kept)
        .and_then(|revision| {
            GeneratedDeckBuild::of(
                cx.model,
                key,
                revision,
                cx.state.generated.shown_text.clone(),
                cx.wb.messages(),
            )
        }) {
        Ok(build) => build,
        Err(refusal) => {
            cx.state.generated.let_go();
            land(cx, key, Err(refusal));
            return;
        }
    };
    if cx.state.generated.inline {
        let answer = build.answer();
        land(cx, key, answer);
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        cx.state.generated.start(key, build);
    }
}

/// What the deck the page shows is built from: the project's generator
/// inputs, the folder its data files are read from, and what binding the deck
/// reads of the model files, the test's setup and options, and the libraries.
/// Equal keys, equal decks.
fn generated_deck_key(cx: &Cx<'_, SourceFeature>) -> Result<crate::product::ContentDigest, String> {
    let project = crate::workbench::lifecycle::project_lifecycle::generated_netlist_input_digest(
        &crate::workbench::lifecycle::project_lifecycle::LifecycleView {
            model: cx.model,
            platform: cx.platform,
            workspace: cx.wb.workspace,
            presentation: cx.peers.results().saved_presentation(),
        },
    )
    .map_err(|error| error.to_string())?;
    let design =
        rspice_app_runs::simulation::controller::prepared_run::design_inspection_input_digest(
            cx.model,
        );
    let folder = cx.model.workspace.content.project.data_root();
    Ok(rspice_vocabulary::canonical::content_digest(
        "rspice.generated-netlist-deck/v2",
        format!("{project}\0{design}\0{folder:?}").as_bytes(),
    ))
}

/// Publish what a build for `key` answered: the deck, which the page then
/// shows and the history keeps the last of, or why it could not be built,
/// which the page states and the Console records once, however often it is
/// built again.
fn land(
    cx: &mut Cx<'_, SourceFeature>,
    key: crate::product::ContentDigest,
    answer: GeneratedDeckAnswer,
) {
    let failed = |cx: &mut Cx<'_, SourceFeature>, refusal: GeneratedRefusal| {
        let refusal = Some(refusal_in(cx, key, refusal));
        if cx.model.netlist_artifacts.generation_refusal != refusal {
            let sentence = refusal
                .as_ref()
                .and_then(GenerationRefusal::refused_sentence)
                .unwrap_or_default();
            cx.model.record(
                LogSeverity::Error,
                LogSource::Studio,
                crate::workbench::menu_bar::netlist_failure_text(
                    &cx.wb.messages().text(MessageId::NetlistGenerationHeading),
                    std::slice::from_ref(&sentence),
                ),
            );
        }
        cx.model.netlist_artifacts.generation_refusal = refusal;
        cx.state.generated.asked = false;
        cx.state.generated.landed();
    };
    let built = match answer {
        Ok(built) => built,
        Err(refusal) => return failed(cx, refusal),
    };
    let next = match next_generated_revision(cx.model, &cx.state.generated) {
        Ok(next) => next,
        Err(error) => return failed(cx, GeneratedRefusal::Kept(error)),
    };
    // The build made the document it lands, at the revision after the last
    // one shown when it was taken; only new inputs move that on, and new
    // inputs let the build go. Should it have moved all the same, the
    // document is made again here.
    let generated_document = if built.document.revision() == next {
        built.document
    } else {
        let Some(artifact) = built.document.generated_artifact().cloned() else {
            let error = cx.wb.messages().text(MessageId::NetlistGenerationNotKept);
            return failed(cx, GeneratedRefusal::Kept(error));
        };
        match publish_generated_document(cx.model, artifact, next, cx.wb.messages()) {
            Ok(document) => document,
            Err(error) => return failed(cx, GeneratedRefusal::Kept(error)),
        }
    };
    if let (Some(previous), Some(current)) = (
        cx.model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .and_then(crate::state::NetlistDocument::generated_artifact),
        generated_document.generated_artifact(),
    ) && previous.content_digest() != current.content_digest()
    {
        let predecessor = previous.clone();
        keep_earlier_build(
            &mut cx.state.netlist,
            &mut cx.state.generated,
            predecessor,
            built.lines_changed,
        );
    }
    cx.state.generated.shown_at =
        Some(rspice_app_state::time_compat::checked_unix_time_ms().unwrap_or(0));
    cx.state.generated.last_revision = Some(generated_document.revision());
    cx.state.generated.shown_files = Some(built.files);
    cx.state.generated.shown_text = built.text;
    #[cfg(not(target_arch = "wasm32"))]
    {
        cx.state.generated.shown_read = built.read;
        cx.state.generated.look = None;
    }
    let Some(generated_artifact) = generated_document.generated_artifact() else {
        let error = cx.wb.messages().text(MessageId::NetlistGenerationNotKept);
        return failed(cx, GeneratedRefusal::Kept(error));
    };
    cx.model.netlist_artifacts.generated_source = generated_artifact.source().to_owned();
    cx.model.netlist_artifacts.generated_document = Some(generated_document);
    cx.model.netlist_artifacts.generated_input_digest = Some(key);
    cx.model.netlist_artifacts.generation_refusal = None;
    crate::workbench::menu_bar::record_netlist_warnings_in(cx.model, built.warnings);
    if std::mem::take(&mut cx.state.generated.asked) {
        let built = cx.wb.messages().text(MessageId::NetlistRebuilt);
        cx.wb.prompt(built);
    }
    cx.state.generated.landed();
}

/// Keep `artifact` among the earlier builds Compare reads, the newest last,
/// unless it is the newest kept already, with when it was shown and how
/// many lines `lines_changed` the build after it changed.
///
/// Every build that differs is kept, even at one revision of the project:
/// an edit to the open drawing leaves the project's revision where it was
/// until it is saved, so a revision names a whole session of edits, not one.
fn keep_earlier_build(
    netlist: &mut crate::workbench::documents::netlist_document::NetlistDocumentState,
    builds: &mut GeneratedBuilds,
    artifact: GeneratedArtifact,
    lines_changed: Option<usize>,
) {
    if netlist
        .generated_history
        .last()
        .is_some_and(|kept| kept.content_digest() == artifact.content_digest())
    {
        return;
    }
    builds.earlier.insert(
        artifact.content_digest(),
        EarlierBuild {
            built_at: builds.shown_at.unwrap_or(0),
            lines_changed,
        },
    );
    netlist.generated_history.push(artifact);
    const RETAINED_GENERATED_REVISIONS: usize = 16;
    let excess = netlist
        .generated_history
        .len()
        .saturating_sub(RETAINED_GENERATED_REVISIONS);
    if excess > 0 {
        netlist.generated_history.drain(..excess);
    }
    builds.earlier.retain(|digest, _| {
        netlist
            .generated_history
            .iter()
            .any(|kept| kept.content_digest() == *digest)
    });
}

/// Let go of the Generated netlist a test's design with nothing to netlist
/// has left behind: it is kept with the earlier builds, and nothing is
/// shown, exported or outlined in its place.
fn let_go_of_generated(cx: &mut Cx<'_, SourceFeature>) {
    let Some(document) = cx.model.netlist_artifacts.generated_document.take() else {
        return;
    };
    if let Some(artifact) = document.generated_artifact() {
        keep_earlier_build(
            &mut cx.state.netlist,
            &mut cx.state.generated,
            artifact.clone(),
            None,
        );
    }
    cx.state.generated.shown_at = None;
    cx.state.generated.shown_text = None;
    cx.model.netlist_artifacts.generated_source.clear();
    cx.model.netlist_artifacts.generated_input_digest = None;
    cx.state.generated.shown_files = None;
}

/// The revision the next Generated netlist takes: the one after the last
/// shown, whether it is still shown or was let go. Its outline is indexed by
/// its id and revision, and its id is always the same, so the revision
/// never goes back.
fn next_generated_revision(
    model: &Model,
    builds: &GeneratedBuilds,
) -> Result<crate::product::ObjectRevision, String> {
    model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .map(NetlistDocument::revision)
        .max(builds.last_revision)
        .map_or(Ok(crate::product::ObjectRevision::INITIAL), |last| {
            last.next().map_err(|error| error.to_string())
        })
}

/// The Generated netlist's one identity: its tab's, whether or not anything
/// is built, and every build's, so a new build is the same document moved
/// on rather than a new one.
#[must_use]
pub fn generated_netlist_id() -> NetlistDocumentId {
    NetlistDocumentId::try_from_uuid(uuid::Uuid::from_u128(
        0x0000_0000_0000_8000_8000_0000_0000_0001,
    ))
    .unwrap_or_default()
}

/// Why a build for `key` was refused, worded as Run words it: a refusal of
/// the run's own preparation says what Run's check says and sends the reader
/// where Run sends them.
fn refusal_in(
    cx: &mut Cx<'_, SourceFeature>,
    key: crate::product::ContentDigest,
    refusal: GeneratedRefusal,
) -> GenerationRefusal {
    match refusal {
        GeneratedRefusal::Run(error) => {
            cx.model.keep_refused_veriloga(error.refused_modules());
            let code = crate::workbench::framework::run_view::RunCodeFacts {
                veriloga_compilation: crate::workbench::slots::veriloga_compilation_in(
                    &cx.state.source_editing,
                ),
                manual_deck: None,
            };
            let host = crate::workbench::framework::run_view::RunView::new(
                &mut *cx.model,
                &mut *cx.runs,
                &mut *cx.wb,
                &*cx.platform,
                &mut cx.peers,
                code,
                cx.commands,
            );
            let issues = rspice_app_runs::workbench::preflight::preparation_issues(&host, &error);
            GenerationRefusal::Refused {
                input: Some(key),
                causes: issues
                    .into_iter()
                    .map(|issue| RefusedCause {
                        observed: issue.observed,
                        required: issue.required,
                        remedy: Some(issue.remediation),
                    })
                    .collect(),
            }
        }
        GeneratedRefusal::Kept(reason) => GenerationRefusal::Refused {
            input: Some(key),
            causes: vec![reason.into()],
        },
    }
}

/// The Generated netlist built from `artifact`: the document the page shows,
/// the same document moved on to it once one is shown.
pub(super) fn publish_generated_document(
    model: &Model,
    artifact: GeneratedArtifact,
    next: crate::product::ObjectRevision,
    messages: MessageCatalog,
) -> Result<NetlistDocument, String> {
    let generated_document = if let Some(existing) = &model.netlist_artifacts.generated_document {
        let mut next = existing.clone();
        let expected_digest = existing
            .generated_artifact()
            .ok_or_else(|| messages.text(MessageId::NetlistGeneratedPreviousMissing))?
            .content_digest();
        next.update_generated_artifact(expected_digest, artifact)
            .map_err(|error| error.to_string())?;
        next
    } else {
        NetlistDocument::from_generated_at(generated_netlist_id(), artifact, next)
            .map_err(|error| error.to_string())?
    };
    Ok(generated_document)
}

/// Why the Generated netlist could not be built: Run's own refusal, or a
/// deck Run would take that the page could not keep.
#[derive(Debug, Clone)]
pub enum GeneratedRefusal {
    /// Run refuses the test as it stands, in Run's words.
    Run(PreparationError),
    /// The deck was built but could not be kept as the Generated netlist.
    Kept(String),
}

impl std::fmt::Display for GeneratedRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run(error) => error.fmt(formatter),
            Self::Kept(reason) => formatter.write_str(reason),
        }
    }
}

/// A build of the Generated netlist, kept: the document the page shows it
/// in, what the deck is written with when it leaves the project, and what
/// the generator raised while writing it.
#[derive(Debug, Clone)]
pub struct GeneratedDeck {
    document: NetlistDocument,
    files: GeneratedDeckFiles,
    /// How many lines it changes from the deck shown when it was taken.
    lines_changed: Option<usize>,
    /// Its text, which the next build counts the lines it changes from.
    text: Option<Arc<str>>,
    /// Every file it read, as each was then.
    #[cfg(not(target_arch = "wasm32"))]
    read: FilesRead,
    warnings: Vec<String>,
}

/// The files a build read, each by its path and what stands for what it
/// held; none for one that could not be told.
#[cfg(not(target_arch = "wasm32"))]
type FilesRead = Arc<
    [(
        std::path::PathBuf,
        Option<crate::workbench::documents::deck_files::Seen>,
    )],
>;

/// `paths`, once each, as they stand after the build that began at `began`
/// read them. A file written since then may have been read before it was, so
/// it counts as changed the next time it is looked at.
#[cfg(not(target_arch = "wasm32"))]
fn files_read<'a>(
    paths: impl Iterator<Item = &'a std::path::Path>,
    began: std::time::SystemTime,
) -> FilesRead {
    let mut paths = paths.collect::<Vec<_>>();
    paths.sort_unstable();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| {
            let seen = crate::workbench::documents::deck_files::read_seen(path)
                .filter(|(_, modified)| modified.is_none_or(|modified| modified < began));
            (path.to_path_buf(), seen)
        })
        .collect()
}

/// What Compare says of an earlier build: when it was shown, and how many
/// lines the build after it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EarlierBuild {
    /// When the build was shown, in milliseconds since the epoch; zero when
    /// that is not known.
    pub built_at: u64,
    pub lines_changed: Option<usize>,
}

/// What the Generated netlist is written with when it leaves the project,
/// from the build that made it: the model libraries' Verilog-A it names,
/// every file it includes and every data file it reads as its run read them,
/// and the check of its models as Run judges them.
#[derive(Debug, Clone)]
pub struct GeneratedDeckFiles {
    /// The deck these are for.
    deck: crate::product::ContentDigest,
    /// How many files the deck reads where they are, by their full path,
    /// when it is written alone: every file it reads but the Verilog-A
    /// copied beside it.
    pub read_in_place: usize,
    pub model_library_veriloga: Vec<rspice_simulation::veriloga::ModelLibraryVerilogAFiles>,
    pub includes: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    /// The data files it reads, or why one of them cannot be read.
    pub data_files: Result<Vec<rspice_simulation::data_files::DeckDataFile>, String>,
    pub model_check: Result<
        Arc<rspice_app_runs::simulation::controller::prepared_run::ExportModelCheck>,
        String,
    >,
}

/// What a build of the Generated netlist answers.
pub type GeneratedDeckAnswer = Result<GeneratedDeck, GeneratedRefusal>;

/// What building the Generated netlist reads, taken from the model on the
/// frame: the deck's request, the design its lines are read back to, the
/// Verilog-A its parts bind, what the artifact records of its inputs, and
/// the revision its document takes.
pub struct GeneratedDeckBuild {
    request: DesignDeckRequest,
    root: CellViewRef,
    veriloga: Vec<BoundVerilogA>,
    input: GenerationInput,
    revision: crate::product::ObjectRevision,
    /// The deck shown when the build was taken, which the build says how
    /// many lines it changes from.
    shown: Option<Arc<str>>,
    messages: MessageCatalog,
}

/// One project Verilog-A source a part of the design binds, with the bundle
/// it is read from as the project holds it now.
pub(super) struct BoundVerilogA {
    instance: String,
    source_key: String,
    module: String,
    bundle: ProjectSourceBundle,
}

impl GeneratedDeckBuild {
    /// What building the Generated netlist of `model` for the inputs `key`
    /// reads. Why it cannot be built, when Run refuses the design.
    pub fn of(
        model: &Model,
        key: crate::product::ContentDigest,
        revision: crate::product::ObjectRevision,
        shown: Option<Arc<str>>,
        messages: MessageCatalog,
    ) -> Result<Self, GeneratedRefusal> {
        Ok(Self {
            request: DesignDeckRequest::of(model).map_err(GeneratedRefusal::Run)?,
            root: model.plan_root_reference(),
            veriloga: bound_veriloga(model, messages).map_err(GeneratedRefusal::Kept)?,
            input: GenerationInput::new(model.workspace.content.project.revision(), key),
            revision,
            shown,
            messages,
        })
    }

    /// Build the deck, its source map, its Verilog-A closure and the
    /// document that shows them: away from the frame, on any thread.
    pub fn answer(self) -> GeneratedDeckAnswer {
        #[cfg(not(target_arch = "wasm32"))]
        let began = std::time::SystemTime::now();
        let deck = self.request.build().map_err(GeneratedRefusal::Run)?;
        #[cfg(not(target_arch = "wasm32"))]
        let read = files_read(
            deck.includes
                .iter()
                .map(rspice_core::netlist::ResolvedIncludeDependency::resolved_path)
                .chain(
                    deck.data_files
                        .iter()
                        .flatten()
                        .filter_map(|file| file.read_from.as_deref()),
                ),
            began,
        );
        // Counted here, away from the frame. The browser builds in the
        // frame, so it counts nothing and keeps no text to count from.
        let off_frame = cfg!(not(target_arch = "wasm32"));
        let lines_changed = self
            .shown
            .as_deref()
            .filter(|_| off_frame)
            .map(|shown| changed_lines(shown, &deck.netlist));
        let text = off_frame.then(|| Arc::from(deck.netlist.as_str()));
        let kept = |error: String| GeneratedRefusal::Kept(error);
        let provenance = GeneratedProvenance::try_new("rspice-netlist-generator/v1", self.input)
            .map_err(|error| kept(error.to_string()))?;
        let source_map =
            generated_source_map(&self.root, &deck.netlist, &deck.line_map).map_err(kept)?;
        let dependencies = generated_project_source_dependencies(
            &self.veriloga,
            &deck.netlist,
            &deck.includes,
            self.messages,
        )
        .map_err(kept)?;
        let artifact = GeneratedArtifact::try_from_utf8(
            provenance,
            deck.netlist.into_bytes(),
            dependencies,
            source_map,
        )
        .map_err(|error| kept(error.to_string()))?;
        // The Verilog-A the deck names by key is copied beside it; every
        // other file it reads, it reads where that file is.
        let read_in_place = deck
            .includes
            .iter()
            .filter(|include| {
                let requested = include.requested_path();
                !self
                    .veriloga
                    .iter()
                    .any(|bound| bound.source_key == requested)
                    && !deck
                        .model_library_veriloga
                        .iter()
                        .any(|library| requested.starts_with(&library.key_prefix))
            })
            .map(rspice_core::netlist::ResolvedIncludeDependency::resolved_path)
            .collect::<std::collections::HashSet<_>>()
            .len()
            + deck.data_files.as_ref().map_or(0, Vec::len);
        let files = GeneratedDeckFiles {
            deck: artifact.content_digest(),
            read_in_place,
            model_library_veriloga: deck.model_library_veriloga,
            includes: deck.includes,
            data_files: deck.data_files,
            model_check: deck.model_check.map(Arc::new),
        };
        let document =
            NetlistDocument::from_generated_at(generated_netlist_id(), artifact, self.revision)
                .map_err(|error| kept(error.to_string()))?;
        Ok(GeneratedDeck {
            document,
            files,
            lines_changed,
            text,
            #[cfg(not(target_arch = "wasm32"))]
            read,
            warnings: deck.warnings,
        })
    }
}

/// How many lines `after` changes from `before`: each run of lines it
/// removes, adds or replaces counts its longer side. Made away from the
/// frame; a diff that would take long is cut short and counted roughly.
fn changed_lines(before: &str, after: &str) -> usize {
    let config = &mut similar::TextDiff::configure();
    #[cfg(not(target_arch = "wasm32"))]
    config.deadline(std::time::Instant::now() + std::time::Duration::from_millis(250));
    config
        .diff_lines(before, after)
        .ops()
        .iter()
        .map(|op| match *op {
            similar::DiffOp::Equal { .. } => 0,
            similar::DiffOp::Delete { old_len, .. } => old_len,
            similar::DiffOp::Insert { new_len, .. } => new_len,
            similar::DiffOp::Replace {
                old_len, new_len, ..
            } => old_len.max(new_len),
        })
        .sum()
}

/// The Generated netlist's build under way, and how builds are made.
#[derive(Debug, Clone)]
pub struct GeneratedBuilds {
    /// The build under way, and the inputs it was taken for. Dropping it
    /// lets its answer go.
    #[cfg(not(target_arch = "wasm32"))]
    job: Option<(crate::product::ContentDigest, Arc<GeneratedDeckJob>)>,
    /// Every file the Generated netlist shown was built from, as each was.
    #[cfg(not(target_arch = "wasm32"))]
    shown_read: FilesRead,
    /// A look at whether those files have changed, under way.
    #[cfg(not(target_arch = "wasm32"))]
    look: Option<FilesLook>,
    /// Build again, though the project asks for the same netlist: a file it
    /// is built from has changed, or the reader asked.
    again: bool,
    /// The reader asked for it to be built again, and is told once it is.
    asked: bool,
    /// The context a finished build asks for its next frame in.
    wake: Option<egui::Context>,
    /// Whether a build runs in the frame that asks for it rather than off
    /// it: in the browser, which has no task threads, and in
    /// tests that read the deck in the frame they asked for it.
    pub inline: bool,
    /// Show in Netlist was pressed while the deck was being built: the
    /// selection is shown once it is.
    pub reveal_selection: bool,
    /// The revision of the last Generated netlist shown, which the next one
    /// passes though the design let go of it in between.
    last_revision: Option<crate::product::ObjectRevision>,
    /// What the Generated netlist shown is written with when it leaves the
    /// project.
    shown_files: Option<GeneratedDeckFiles>,
    /// When the Generated netlist shown was shown.
    shown_at: Option<u64>,
    /// The text of the Generated netlist shown, made with it away from the
    /// frame, which the next build counts the lines it changes from.
    shown_text: Option<Arc<str>>,
    /// What Compare says of each earlier build kept, by its deck.
    earlier: std::collections::HashMap<crate::product::ContentDigest, EarlierBuild>,
}

// Derivable only in a desktop build without test support: tests and the
// browser build in the frame, so `inline` starts true there.
#[allow(clippy::derivable_impls)]
impl Default for GeneratedBuilds {
    fn default() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            job: None,
            #[cfg(not(target_arch = "wasm32"))]
            shown_read: Arc::from([]),
            #[cfg(not(target_arch = "wasm32"))]
            look: None,
            again: false,
            asked: false,
            wake: None,
            inline: cfg!(any(test, feature = "test-support", target_arch = "wasm32")),
            reveal_selection: false,
            last_revision: None,
            shown_files: None,
            shown_at: None,
            shown_text: None,
            earlier: std::collections::HashMap::new(),
        }
    }
}

impl GeneratedBuilds {
    /// What Compare says of the earlier build `artifact`.
    #[must_use]
    pub fn earlier_build(&self, artifact: &GeneratedArtifact) -> Option<EarlierBuild> {
        self.earlier.get(&artifact.content_digest()).copied()
    }

    /// What `document` is written with when it leaves the project, when it
    /// is the Generated netlist shown.
    #[must_use]
    pub fn files_of(&self, document: &NetlistDocument) -> Option<&GeneratedDeckFiles> {
        self.shown_files.as_ref().filter(|files| {
            document
                .generated_artifact()
                .is_some_and(|artifact| artifact.content_digest() == files.deck)
        })
    }

    /// Have finished builds ask for their next frame in `ctx`.
    pub(crate) fn wake_in(&mut self, ctx: &egui::Context) {
        if self.wake.is_none() {
            self.wake = Some(ctx.clone());
        }
    }

    /// The context a finished build asks for its next frame in.
    pub(super) const fn wake(&self) -> Option<&egui::Context> {
        self.wake.as_ref()
    }

    /// Look again at the files the netlist is built from, whose `refusal`
    /// stands when it could not be built. Those of the netlist shown are
    /// compared away from the frame, since one may be on a slow share, and
    /// the netlist is built again when one has changed. A netlist that could
    /// not be built is tried again: what it lacked may be there now.
    pub fn look_again(&mut self, refusal: Option<&GenerationRefusal>) {
        if self.under_way() {
            return;
        }
        if matches!(refusal, Some(GenerationRefusal::Refused { .. })) {
            self.again = true;
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.look.is_none() && !self.shown_read.is_empty() {
            self.look = Some(FilesLook::start(
                Arc::clone(&self.shown_read),
                self.wake.clone(),
            ));
        }
    }

    /// Build the netlist again whatever its files look like, and say so
    /// once it is built.
    pub fn rebuild(&mut self) {
        self.let_go();
        self.again = true;
        self.asked = true;
    }

    /// Whether the netlist shown waits for a look at its files, and for how
    /// long it has.
    #[must_use]
    pub fn looking_for(&self) -> Option<std::time::Duration> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.look.as_ref().map(|look| look.began.elapsed())
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Take what a finished look found: the netlist is built again when a
    /// file has changed.
    fn take_look(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(changed) = self
            .look
            .as_ref()
            .and_then(|look| look.changed.get().copied())
        {
            self.look = None;
            self.again |= changed;
        }
    }

    /// Block until the look at the files, when one is under way, has ended.
    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    pub fn wait_for_look(&self) {
        if let Some(look) = &self.look {
            look.changed.wait();
        }
    }

    /// Whether a build for the inputs `key` is under way.
    #[must_use]
    pub fn building(&self, key: crate::product::ContentDigest) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.job
                .as_ref()
                .is_some_and(|(built_for, _)| *built_for == key)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = key;
            false
        }
    }

    /// Whether a build is under way, for any inputs.
    #[must_use]
    pub fn under_way(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.job.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Whether the selection Show in Netlist waited to show is due now: its
    /// build has answered and the Netlist page is still the one shown. A
    /// reveal the reader left the page before is dropped.
    pub fn reveal_due(&mut self, netlist_shown: bool) -> bool {
        if !self.reveal_selection || self.under_way() {
            return false;
        }
        self.reveal_selection = false;
        netlist_shown
    }

    /// A build has been published: a selection waiting on it asks for the
    /// frame that shows it.
    fn landed(&self) {
        if self.reveal_selection
            && let Some(ctx) = &self.wake
        {
            ctx.request_repaint();
        }
    }

    /// Let the build under way go: its inputs have moved on.
    fn let_go(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.job = None;
        }
    }

    /// Start building for the inputs `key`, letting any build for others go.
    #[cfg(not(target_arch = "wasm32"))]
    fn start(&mut self, key: crate::product::ContentDigest, build: GeneratedDeckBuild) {
        let wake = self.wake.clone();
        self.job = Some((
            key,
            Arc::new(GeneratedDeckJob::start(build, move || {
                if let Some(ctx) = &wake {
                    ctx.request_repaint();
                }
            })),
        ));
    }

    /// The finished build's answer, with the inputs it was built for.
    #[cfg(not(target_arch = "wasm32"))]
    fn take_answer(&mut self) -> Option<(crate::product::ContentDigest, GeneratedDeckAnswer)> {
        let (key, job) = self.job.as_ref()?;
        let answer = job.take()?;
        let key = *key;
        self.job = None;
        Some((key, answer))
    }

    /// Block until the build under way has answered.
    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    pub fn wait_for_generated_deck(&self) {
        if let Some((_, job)) = &self.job {
            job.wait();
        }
    }
}

/// A look, on the threads kept for what a view starts, at whether any file
/// the netlist shown was built from has changed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct FilesLook {
    began: std::time::Instant,
    /// Whether one has, once it is known.
    changed: Arc<std::sync::OnceLock<bool>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FilesLook {
    fn start(files: FilesRead, wake: Option<egui::Context>) -> Self {
        let look = Self {
            began: std::time::Instant::now(),
            changed: Arc::default(),
        };
        let changed = Arc::clone(&look.changed);
        rspice_simulation::runner::spawn_for_view(
            std::any::type_name::<Self>(),
            move || {
                files.iter().any(|(path, seen)| {
                    crate::workbench::documents::deck_files::read_seen(path) != *seen
                })
            },
            move |outcome| {
                // Should the look itself fail, the build says what is wrong.
                let _ = changed.set(outcome.unwrap_or(true));
                if let Some(ctx) = wake {
                    ctx.request_repaint();
                }
            },
        );
        look
    }
}

/// A build of the Generated netlist on the threads kept for what a view
/// starts, so the page keeps its frame while the model files and includes
/// are read, and has its netlist while a run goes on. Dropping the job lets
/// its answer go.
#[cfg(not(target_arch = "wasm32"))]
pub struct GeneratedDeckJob {
    abort: Arc<AtomicBool>,
    /// The answer once it is ready, and the signal that it is.
    answer: Arc<(Mutex<Answered>, Condvar)>,
}

/// What a [`GeneratedDeckJob`] has answered.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Answered {
    /// The answer, until it is taken.
    answer: Option<GeneratedDeckAnswer>,
    /// Whether the job has answered, taken or not: what a test waits on.
    #[cfg(any(test, feature = "test-support"))]
    done: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl GeneratedDeckJob {
    /// Start building what `build` reads. `wake` is called once, from the
    /// working thread, when the answer is ready.
    fn start(build: GeneratedDeckBuild, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let job = Self {
            abort: Arc::new(AtomicBool::new(false)),
            answer: Arc::new((Mutex::new(Answered::default()), Condvar::new())),
        };
        let abort = Arc::clone(&job.abort);
        let answer = Arc::clone(&job.answer);
        let dropped = Arc::clone(&job.abort);
        let doing = build.messages.text(MessageId::NetlistGenerationUnderWay);
        rspice_simulation::runner::spawn_for_view(
            doing,
            move || (!abort.load(Ordering::Relaxed)).then(|| build.answer()),
            move |outcome| {
                let outcome = outcome
                    .unwrap_or_else(|stopped| Some(Err(GeneratedRefusal::Kept(stopped))))
                    .filter(|_| !dropped.load(Ordering::Relaxed));
                if let Some(outcome) = outcome {
                    answered(&answer, outcome);
                    wake();
                }
            },
        );
        job
    }

    /// The answer, once it is ready; `None` while the job works. The answer
    /// is handed over once.
    fn take(&self) -> Option<GeneratedDeckAnswer> {
        self.answer
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .answer
            .take()
    }

    /// Block until the job has answered.
    #[cfg(any(test, feature = "test-support"))]
    fn wait(&self) {
        let (slot, ready) = &*self.answer;
        let _answered = ready
            .wait_while(
                slot.lock().unwrap_or_else(PoisonError::into_inner),
                |answered| !answered.done,
            )
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Hand `outcome` to the job whose answer `slot` holds.
#[cfg(not(target_arch = "wasm32"))]
fn answered(slot: &(Mutex<Answered>, Condvar), outcome: GeneratedDeckAnswer) {
    let (answer, ready) = slot;
    *answer.lock().unwrap_or_else(PoisonError::into_inner) = Answered {
        answer: Some(outcome),
        #[cfg(any(test, feature = "test-support"))]
        done: true,
    };
    ready.notify_all();
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for GeneratedDeckJob {
    fn drop(&mut self) {
        self.abort.store(true, Ordering::Relaxed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Debug for GeneratedDeckJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GeneratedDeckJob")
            .field("aborted", &self.abort.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// Every project Verilog-A source a part of the test's design binds, once
/// each, checked against the bundle the project holds: what the deck's
/// Verilog-A closure is read from away from the frame.
pub(super) fn bound_veriloga(
    model: &Model,
    messages: MessageCatalog,
) -> Result<Vec<BoundVerilogA>, String> {
    let projection = model
        .plan_execution_projection()
        .map_err(|error| error.to_string())?;
    let mut retained_keys = std::collections::HashSet::new();
    let mut bound = Vec::new();
    for execution in projection.plan().distinct_bindings() {
        let Some(binding) = execution.project_veriloga() else {
            continue;
        };
        if !retained_keys.insert(binding.source_key().to_owned()) {
            continue;
        }
        let bundle = model
            .workspace
            .content
            .project_sources
            .get_bundle(binding.source_bundle_id())
            .ok_or_else(|| {
                messages.format(
                    MessageId::NetlistGenerationSourceGone,
                    &[("instance", &execution.instance_path().to_string())],
                )
            })?;
        if bundle.closure_digest() != binding.source_closure_digest() {
            return Err(messages.format(
                MessageId::NetlistGenerationSourceChanged,
                &[("file", &bundle.shown_path(bundle.root().logical_path()))],
            ));
        }
        bound.push(BoundVerilogA {
            instance: execution.instance_path().to_string(),
            source_key: binding.source_key().to_owned(),
            module: binding.selected_module().to_owned(),
            bundle: bundle.clone(),
        });
    }
    Ok(bound)
}

/// The files the deck `source` reads: each Verilog-A source in `veriloga`,
/// at the directive that names it, with every file it reads; then every
/// other file the deck's own lines include, as the run read it. The
/// directive names a source by its key, or by the file it was read from
/// once the run's includes were named by the paths they resolved to
/// (`includes`).
pub(super) fn generated_project_source_dependencies(
    veriloga: &[BoundVerilogA],
    source: &str,
    includes: &[rspice_core::netlist::ResolvedIncludeDependency],
    messages: MessageCatalog,
) -> Result<Vec<crate::state::DependencyMetadata>, String> {
    let include_directives = crate::state::parse_include_directives(source);
    let mut dependencies = Vec::new();
    for bound in veriloga {
        let names_source = |locator: &str| {
            locator == bound.source_key
                || includes.iter().any(|include| {
                    include.requested_path() == bound.source_key
                        && names_read_file(locator, include)
                })
        };
        let bundle = &bound.bundle;
        let include_index = include_directives
            .iter()
            .position(|directive| names_source(directive.locator()))
            .ok_or_else(|| {
                messages.format(
                    MessageId::NetlistGenerationIncludeMissing,
                    &[("instance", &bound.instance)],
                )
            })?;
        let root_locator = crate::state::SourceLocator::try_new(
            bound.source_key.as_str(),
            bundle.root().logical_path(),
        )
        .map_err(|error| error.to_string())?;
        let closure =
            crate::workbench::documents::source_editing::project_bundle_closure_for_provenance(
                bundle,
                &bound.module,
            )
            .map_err(|failure| {
                messages.format(
                    MessageId::NetlistGenerationSourceUnreadable,
                    &[
                        ("instance", &bound.instance),
                        ("error", &failure.to_string()),
                    ],
                )
            })?;
        let read_root = closure
            .dependency_closure
            .first()
            .filter(|dependency| {
                dependency
                    .logical_path
                    .eq_ignore_ascii_case(bundle.root().logical_path())
            })
            .ok_or_else(|| {
                messages.format(
                    MessageId::NetlistGenerationMainFileUnread,
                    &[
                        ("instance", &bound.instance),
                        ("file", &bundle.shown_path(bundle.root().logical_path())),
                    ],
                )
            })?;
        let locator = include_directives
            .get(include_index)
            .map_or(bound.source_key.as_str(), |directive| directive.locator());
        dependencies.push(
            crate::state::DependencyMetadata::unresolved_direct_to(
                include_index,
                locator,
                root_locator.clone(),
            )
            .map_err(|error| error.to_string())?
            .resolve_utf8(read_root.source.as_bytes().to_vec())
            .map_err(|error| error.to_string())?,
        );
        for edge in &closure.include_graph {
            let parent = closure
                .dependency_closure
                .iter()
                .find(|dependency| {
                    dependency
                        .logical_path
                        .eq_ignore_ascii_case(&edge.including_path)
                })
                .ok_or_else(|| {
                    messages.format(
                        MessageId::NetlistGenerationIncludingFileUnread,
                        &[
                            ("file", &bundle.shown_path(&edge.including_path)),
                            ("included", &bundle.shown_path(&edge.included_path)),
                        ],
                    )
                })?;
            let child = closure
                .dependency_closure
                .iter()
                .find(|dependency| {
                    dependency
                        .logical_path
                        .eq_ignore_ascii_case(&edge.included_path)
                })
                .ok_or_else(|| {
                    messages.format(
                        MessageId::NetlistGenerationIncludedFileUnread,
                        &[
                            ("file", &bundle.shown_path(&edge.included_path)),
                            ("including", &bundle.shown_path(&edge.including_path)),
                        ],
                    )
                })?;
            let parent_locator = compiler_dependency_locator(
                &bound.source_key,
                bundle.root().logical_path(),
                parent,
                &root_locator,
                messages,
            )?;
            let child_locator = compiler_dependency_locator(
                &bound.source_key,
                bundle.root().logical_path(),
                child,
                &root_locator,
                messages,
            )?;
            dependencies.push(
                crate::state::DependencyMetadata::unresolved_transitive_to(
                    parent_locator,
                    edge.include_index,
                    edge.requested_path.clone(),
                    child_locator,
                )
                .map_err(|error| error.to_string())?
                .resolve_utf8(child.source.as_bytes().to_vec())
                .map_err(|error| error.to_string())?,
            );
        }
    }
    let locators = include_directives
        .iter()
        .map(|directive| directive.locator())
        .collect::<Vec<_>>();
    dependencies.extend(read_includes(&locators, &dependencies, includes)?);
    Ok(dependencies)
}

/// Whether `locator` is the path the run found `include` at, as a netlist
/// whose includes were named by those paths writes it.
fn names_read_file(
    locator: &str,
    include: &rspice_core::netlist::ResolvedIncludeDependency,
) -> bool {
    [include.resolution().resolved(), include.resolved_path()]
        .into_iter()
        .any(|path| rspice_design::deck::written_path(path).to_string_lossy() == locator)
}

/// Each include directive of the deck's own lines, by the file it names
/// (`directives`, in the deck's order), that `known` does not already cover,
/// resolved to the file the run read for it (`includes`): the
/// outline and the include's tab say what Run read, by the path the run
/// found, rather than calling the file unresolved. A directive the run read
/// no file for is left for the document to mark unresolved.
fn read_includes(
    directives: &[&str],
    known: &[crate::state::DependencyMetadata],
    includes: &[rspice_core::netlist::ResolvedIncludeDependency],
) -> Result<Vec<crate::state::DependencyMetadata>, String> {
    use rspice_core::netlist::ResolvedIncludeDependency;
    // A file an included file reads is included by that file, not by the
    // deck's own lines.
    let nested = includes
        .iter()
        .map(ResolvedIncludeDependency::resolved_path)
        .collect::<std::collections::HashSet<_>>();
    let mut read = Vec::new();
    for (index, &locator) in directives.iter().enumerate() {
        if known
            .iter()
            .any(|dependency| dependency.direct_include_index() == Some(index))
        {
            continue;
        }
        let Some(include) = includes.iter().find(|include| {
            !nested.contains(include.owner_path())
                && (include.requested_path() == locator || names_read_file(locator, include))
        }) else {
            continue;
        };
        // Named as the deck names it: by the path the search chose, before
        // links resolve, where that path is absolute.
        let chosen = include.resolution().resolved();
        let path = if chosen.is_absolute() {
            chosen
        } else {
            include.resolved_path()
        };
        let identity = path.to_string_lossy().into_owned();
        let name = path.file_name().map_or_else(
            || identity.clone(),
            |name| name.to_string_lossy().into_owned(),
        );
        let file = crate::state::SourceLocator::try_new(identity.clone(), name)
            .and_then(|file| file.with_native_origin(identity))
            .map_err(|error| error.to_string())?;
        read.push(
            crate::state::DependencyMetadata::unresolved_direct_to(index, locator, file)
                .map_err(|error| error.to_string())?
                .resolve_utf8(include.source().as_bytes().to_vec())
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(read)
}

fn project_bundle_locator(
    source_key: &str,
    logical_path: &str,
) -> Result<crate::state::SourceLocator, String> {
    crate::state::SourceLocator::try_new(format!("{source_key}#/{logical_path}"), logical_path)
        .map_err(|error| error.to_string())
}

fn compiler_dependency_locator(
    source_key: &str,
    root_path: &str,
    dependency: &rspice_veriloga::VirtualSourceDependency,
    root_locator: &crate::state::SourceLocator,
    messages: MessageCatalog,
) -> Result<crate::state::SourceLocator, String> {
    if dependency.logical_path.eq_ignore_ascii_case(root_path) {
        return Ok(root_locator.clone());
    }
    if dependency.origin == rspice_veriloga::SourceDocumentOrigin::BuiltIn {
        let name = dependency
            .logical_path
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                messages.format(
                    MessageId::NetlistGenerationBuiltInUnnamed,
                    &[("path", &dependency.logical_path)],
                )
            })?;
        return crate::state::SourceLocator::try_new(
            format!("__rspice_builtin__/veriloga/{name}"),
            dependency.logical_path.clone(),
        )
        .map_err(|error| error.to_string());
    }
    project_bundle_locator(source_key, &dependency.logical_path)
}

/// The netlist's line map as the netlist document keeps it: each line's cell
/// view, the component its card writes, the nets it connects and the SPICE
/// directive note it was written from, as the generator recorded them while
/// writing the line. A line no cell view writes belongs to the netlist of
/// `root`, the design the test simulates.
///
/// A note is written as one block: a comment that opens it, the note's lines
/// as they stand, and a comment that closes it, each recorded for the note.
/// So the note's line a deck line is counts from the block's first line, and
/// the two comments are none of its lines.
pub(super) fn generated_source_map(
    root: &CellViewRef,
    source: &str,
    line_map: &[rspice_simulation::netlist_gen::WrittenLine],
) -> Result<Vec<GeneratedSourceMapEntry>, String> {
    let same_note = |index: usize, written: &rspice_simulation::netlist_gen::WrittenLine| {
        line_map
            .get(index)
            .is_some_and(|other| other.note == written.note && other.cell_view == written.cell_view)
    };
    let mut block_start = 0;
    source
        .lines()
        .enumerate()
        .map(|(index, _)| {
            let written = line_map.get(index);
            let note = written.and_then(|written| {
                let note = written.note?;
                if index == 0 || !same_note(index - 1, written) {
                    block_start = index;
                }
                let line = index - block_start;
                let closing = !same_note(index + 1, written);
                Some((note, (line > 0 && !closing).then_some(line)))
            });
            let view = written
                .and_then(|written| written.cell_view.as_ref())
                .unwrap_or(root);
            let entry = GeneratedSourceMapEntry::try_new(
                index + 1,
                format!("{}/{}", view.library, view.cell),
                view.key(),
                written.and_then(|written| written.element.clone()),
                written
                    .and_then(|written| written.component)
                    .map(|component| {
                        GeneratedSourceMapEntry::component_identity_for(&view.key(), component)
                    }),
            )
            .map_err(|error| error.to_string())?;
            let entry = entry.with_nets(
                written
                    .map(|written| written.nets.clone())
                    .unwrap_or_default(),
            );
            Ok(match note {
                Some((note, line)) => entry.with_directive_note(note, line),
                None => entry,
            })
        })
        .collect()
}
