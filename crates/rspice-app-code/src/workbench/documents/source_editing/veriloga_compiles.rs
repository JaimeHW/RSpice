//! Where each Verilog-A module stands with the compiler.
//!
//! A compile belongs to the module it compiled, not to whichever editor is in
//! front when it lands. Every module keeps its own record: the last compile
//! of it this session, with the text it compiled, and what the check made
//! while the text is written last found. What the project already keeps of
//! earlier sessions, its compile history, answers for a module this session
//! has not compiled, so a module compiled yesterday reads as compiled today.
//!
//! A record never goes stale by being cleared: it is of the text whose
//! digest it carries, and that text either is the source's text now or is
//! not.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use rspice_simulation::project_veriloga::VerilogASourceOperationToken;

use super::SelectedVerilogASource;
use super::page::PendingVerilogACompile;
use crate::product::ContentDigest;
use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::state::{
    CellViewRef, LibraryManager, ProjectSourceBundle, ProjectSourceId,
    ProjectSourceQualificationDisposition, ProjectSourceRegistry, VerilogACompileReceipt,
};
use crate::workbench::app_state::diagnostic_store::VerilogACollection;

/// Which module a record is of: the source that holds it and the module its
/// view selects. `None` while the view leaves the choice to the compiler.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VerilogAModuleKey {
    pub bundle_id: ProjectSourceId,
    pub module: Option<String>,
}

impl VerilogAModuleKey {
    #[must_use]
    pub fn of(selected: &SelectedVerilogASource) -> Self {
        Self {
            bundle_id: selected.bundle().id(),
            module: selected.selected_module().map(str::to_owned),
        }
    }

    /// The module a receipt compiled.
    #[must_use]
    pub fn of_receipt(receipt: &VerilogACompileReceipt) -> Self {
        Self {
            bundle_id: receipt.compilation.token().bundle_id,
            module: Some(receipt.compilation.report().abi.module_name.to_string()),
        }
    }
}

/// What one compile of a module made of it.
#[derive(Debug, Clone)]
pub enum VerilogAModuleOutcome {
    /// It compiled: the receipt, with what the compiler advised.
    Compiled(Box<VerilogACompileReceipt>),
    /// It did not: the errors that refused it, with whatever else was found.
    Failed(Arc<SourceDiagnosticCollection>),
}

/// One compile of a module, of the text its token names.
#[derive(Debug, Clone)]
pub struct VerilogAModuleCompile {
    pub token: VerilogASourceOperationToken,
    /// How long it took, where it was timed here.
    pub duration: Option<Duration>,
    pub outcome: VerilogAModuleOutcome,
}

impl VerilogAModuleCompile {
    /// What the compile found: a pass's advisories, a refusal's findings.
    #[must_use]
    pub fn findings(&self) -> &Arc<SourceDiagnosticCollection> {
        match &self.outcome {
            VerilogAModuleOutcome::Compiled(receipt) => &receipt.diagnostics,
            VerilogAModuleOutcome::Failed(findings) => findings,
        }
    }

    #[must_use]
    pub fn receipt(&self) -> Option<&VerilogACompileReceipt> {
        match &self.outcome {
            VerilogAModuleOutcome::Compiled(receipt) => Some(receipt),
            VerilogAModuleOutcome::Failed(_) => None,
        }
    }
}

/// What is known of one module.
#[derive(Debug, Clone, Default)]
pub struct VerilogAModuleRecord {
    /// The last compile of the module this session.
    pub compile: Option<VerilogAModuleCompile>,
    /// What the last check made while the text was written found, and of
    /// which text.
    pub check: Option<(ContentDigest, Arc<SourceDiagnosticCollection>)>,
    /// What the compile history keeps of the compile of the text the source
    /// holds now: an earlier session's, or a run's.
    recorded: Option<RecordedVerilogACompile>,
}

/// What a source's compile history keeps of one compile of a module.
#[derive(Debug, Clone)]
struct RecordedVerilogACompile {
    /// The history entry's sequence.
    sequence: u64,
    /// The text it compiled.
    digest: ContentDigest,
    findings: Arc<SourceDiagnosticCollection>,
    refused_a_run: bool,
}

/// Those of `findings` that `seen` does not hold yet, which then does.
fn not_yet_listed(
    findings: Arc<SourceDiagnosticCollection>,
    seen: &mut std::collections::HashSet<uuid::Uuid>,
) -> Arc<SourceDiagnosticCollection> {
    let new = findings
        .iter()
        .filter(|finding| seen.insert(finding.canonical.diagnostic_id))
        .cloned()
        .collect::<Vec<_>>();
    if new.len() == findings.len() {
        return findings;
    }
    // Part of a collection within its limits is within them.
    SourceDiagnosticCollection::try_new(new).map_or(findings, Arc::new)
}

/// Whether `entry` is of a run the module stopped: the compiler refused the
/// text for the deck the run built, whatever it made of the text before.
fn refused_a_run(entry: &crate::state::ProjectSourceQualificationRecord) -> bool {
    entry.trigger == crate::state::ProjectSourceCompileTrigger::Run
        && entry.disposition == ProjectSourceQualificationDisposition::Failed
}

/// A compile asked for while another one runs, waiting its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingVerilogACompile {
    /// The cell view the compile was asked from, whose module it compiles.
    pub view: CellViewRef,
    pub key: VerilogAModuleKey,
}

/// Where a module stands with the compiler, as every surface says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerilogAModuleStanding {
    /// Compiling, for this long so far.
    Compiling(Duration),
    /// Waiting for the compile in front of it to finish.
    Waiting,
    /// Never compiled.
    NotCompiled,
    /// The text as it stands compiled, with this many warnings and notes.
    Compiled {
        warnings: usize,
        notes: usize,
        /// Its ports are not those of the cell's schematic.
        ports_differ: bool,
    },
    /// The text has changed since the last compile of it.
    Edited,
    /// The text as it stands did not compile, for this many errors.
    Failed { errors: usize },
}

/// The findings that stand for a module, and whether they are of the text
/// its source holds now.
#[derive(Debug, Clone)]
pub struct VerilogAModuleFindings {
    pub findings: Arc<SourceDiagnosticCollection>,
    pub current: bool,
}

/// Every module's record, the compiles running and waiting, and the digest
/// of each source's text as it stands.
#[derive(Debug, Clone, Default)]
pub struct VerilogACompiles {
    records: BTreeMap<VerilogAModuleKey, VerilogAModuleRecord>,
    /// The compile under way.
    pub(crate) running: Option<PendingVerilogACompile>,
    /// The compiles asked for since, in the order they were asked for.
    pub(crate) waiting: VecDeque<WaitingVerilogACompile>,
    /// The module whose compile landed last.
    latest: Option<VerilogAModuleKey>,
    /// The digest of each source's text, at the revision it was taken at,
    /// with the last compile history entry read from it.
    digests: BTreeMap<ProjectSourceId, (u64, ContentDigest, u64)>,
    /// Sources edited since their digest was last taken.
    edited: Vec<ProjectSourceId>,
    /// Modules no view compiles any more, whose records a history step may
    /// bring back, and the library revision they were found at.
    left: Vec<VerilogAModuleKey>,
    left_at: u64,
    /// What stands for each module, as Problems lists it.
    listed: Vec<VerilogACollection>,
    /// A compile whose result was thrown away because its source changed
    /// while it ran, by the module's name, for the status bar to say.
    pub(crate) discarded_unannounced: Option<String>,
}

impl VerilogACompiles {
    /// The record of `key`, or of the module the compiler chose for a view
    /// that names none.
    #[must_use]
    pub fn record(&self, key: &VerilogAModuleKey) -> Option<&VerilogAModuleRecord> {
        self.records.get(key).or_else(|| {
            key.module
                .is_none()
                .then(|| {
                    self.records
                        .iter()
                        .find(|(held, _)| held.bundle_id == key.bundle_id)
                        .map(|(_, record)| record)
                })
                .flatten()
        })
    }

    /// Every module's record.
    pub fn records(&self) -> impl Iterator<Item = (&VerilogAModuleKey, &VerilogAModuleRecord)> {
        self.records.iter()
    }

    fn record_mut(&mut self, key: &VerilogAModuleKey) -> &mut VerilogAModuleRecord {
        self.records.entry(key.clone()).or_default()
    }

    /// Whether any compile is running or waiting.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.running.is_some() || !self.waiting.is_empty()
    }

    /// The compile under way.
    #[must_use]
    pub fn running(&self) -> Option<&PendingVerilogACompile> {
        self.running.as_ref()
    }

    /// The compiles waiting, first to start first.
    pub fn waiting(&self) -> impl Iterator<Item = &WaitingVerilogACompile> {
        self.waiting.iter()
    }

    /// List `findings` for `bundle` in Problems as they stand, as a module's
    /// would be.
    #[cfg(any(test, feature = "test-support"))]
    pub fn list_for_test(
        &mut self,
        bundle: ProjectSourceId,
        findings: Arc<SourceDiagnosticCollection>,
        current: bool,
    ) {
        self.listed.push(VerilogACollection {
            bundle,
            findings,
            current,
        });
    }

    /// Put `pending` under way, as a compile the frame loop started.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_running(&mut self, pending: PendingVerilogACompile) {
        self.running = Some(pending);
    }

    /// The compile under way, to change.
    #[cfg(any(test, feature = "test-support"))]
    pub fn running_mut(&mut self) -> Option<&mut PendingVerilogACompile> {
        self.running.as_mut()
    }

    /// The compile that landed last, to change.
    #[cfg(any(test, feature = "test-support"))]
    pub fn latest_mut(&mut self) -> Option<&mut VerilogAModuleCompile> {
        let key = self.latest.as_ref()?;
        self.records.get_mut(key)?.compile.as_mut()
    }

    /// Whether `key` is compiling or waiting to.
    #[must_use]
    pub fn compiling(&self, key: &VerilogAModuleKey) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.key == *key)
            || self.waiting.iter().any(|waiting| waiting.key == *key)
    }

    /// The receipt of the compile that landed last, if it passed.
    #[must_use]
    pub fn latest_receipt(&self) -> Option<&VerilogACompileReceipt> {
        self.latest
            .as_ref()
            .and_then(|key| self.records.get(key))
            .and_then(|record| record.compile.as_ref())
            .and_then(VerilogAModuleCompile::receipt)
    }

    /// The findings of the compile that landed last, if it failed.
    #[must_use]
    pub fn latest_failure(&self) -> Option<&Arc<SourceDiagnosticCollection>> {
        self.latest
            .as_ref()
            .and_then(|key| self.records.get(key))
            .and_then(|record| record.compile.as_ref())
            .and_then(|compile| match &compile.outcome {
                VerilogAModuleOutcome::Failed(findings) => Some(findings),
                VerilogAModuleOutcome::Compiled(_) => None,
            })
    }

    /// The receipt of the last compile of `key`, of whatever text.
    #[must_use]
    pub fn receipt(&self, key: &VerilogAModuleKey) -> Option<&VerilogACompileReceipt> {
        self.record(key)
            .and_then(|record| record.compile.as_ref())
            .and_then(VerilogAModuleCompile::receipt)
    }

    /// Mutable access to the receipt of the last compile of `key`.
    pub fn receipt_mut(&mut self, key: &VerilogAModuleKey) -> Option<&mut VerilogACompileReceipt> {
        self.records
            .get_mut(key)
            .and_then(|record| record.compile.as_mut())
            .and_then(|compile| match &mut compile.outcome {
                VerilogAModuleOutcome::Compiled(receipt) => Some(receipt.as_mut()),
                VerilogAModuleOutcome::Failed(_) => None,
            })
    }

    /// Keep `compile` as the last compile of `key`, the one landed last.
    pub fn land(&mut self, key: VerilogAModuleKey, compile: VerilogAModuleCompile) {
        // A view that left the module to the compiler names it once it has
        // compiled: the record goes under that name.
        let key = match (&key.module, &compile.outcome) {
            (None, VerilogAModuleOutcome::Compiled(receipt)) => {
                self.records.remove(&key);
                VerilogAModuleKey::of_receipt(receipt)
            }
            _ => key,
        };
        // A source no frame has read yet is read as the compile found it,
        // until the next frame reads it.
        self.digests.entry(key.bundle_id).or_insert((
            compile.token.revision,
            compile.token.closure_digest,
            0,
        ));
        self.record_mut(&key).compile = Some(compile);
        self.latest = Some(key);
        self.refresh_listed();
    }

    /// Keep a receipt a command compiled in place, a starter module's.
    pub fn keep_receipt(&mut self, receipt: VerilogACompileReceipt) {
        let key = VerilogAModuleKey::of_receipt(&receipt);
        let token = receipt.compilation.token();
        self.land(
            key,
            VerilogAModuleCompile {
                token,
                duration: None,
                outcome: VerilogAModuleOutcome::Compiled(Box::new(receipt)),
            },
        );
    }

    /// Keep what the check of `key`'s text whose digest is `digest` found.
    pub fn keep_check(
        &mut self,
        key: &VerilogAModuleKey,
        digest: ContentDigest,
        findings: Arc<SourceDiagnosticCollection>,
    ) {
        self.record_mut(key).check = Some((digest, findings));
        self.refresh_listed();
    }

    /// The digest of `bundle`'s text as it stands.
    #[must_use]
    pub fn digest_of(&self, bundle: &ProjectSourceBundle) -> ContentDigest {
        self.digests
            .get(&bundle.id())
            .filter(|(revision, _, _)| *revision == bundle.revision().get())
            .map_or_else(|| bundle.closure_digest(), |(_, digest, _)| *digest)
    }

    /// Take in what the project holds now, once a frame: the digest of each
    /// source whose text moved, the findings its compile history keeps of the
    /// compile of that text, and the modules its views have left. Only a
    /// source whose revision or history moved is read again, and the views
    /// only once the library has changed.
    pub fn sync(&mut self, sources: &ProjectSourceRegistry, libraries: &LibraryManager) {
        let mut changed = !self.edited.is_empty();
        let mut seen = Vec::new();
        for bundle in sources.iter_bundles() {
            let id = bundle.id();
            seen.push(id);
            let revision = bundle.revision().get();
            let sequence = bundle
                .qualifications()
                .last()
                .map_or(0, crate::state::ProjectSourceQualificationRecord::sequence);
            if self
                .digests
                .get(&id)
                .is_some_and(|(held, _, read)| *held == revision && *read == sequence)
            {
                continue;
            }
            let digest = match self.digests.get(&id) {
                Some((held, digest, _)) if *held == revision => *digest,
                _ => bundle.closure_digest(),
            };
            self.digests.insert(id, (revision, digest, sequence));
            self.take_recorded(bundle, digest);
            changed = true;
        }
        let held = (self.digests.len(), self.records.len());
        self.digests.retain(|id, _| seen.contains(id));
        self.records.retain(|key, _| seen.contains(&key.bundle_id));
        self.edited.clear();
        changed |= self.left_at != libraries.revision()
            || held != (self.digests.len(), self.records.len());
        if changed {
            self.left_at = libraries.revision();
            self.left = self
                .records
                .keys()
                .filter(|key| {
                    let bundle = sources.get_bundle(key.bundle_id);
                    key.module
                        .as_deref()
                        .zip(bundle)
                        .is_some_and(|(module, bundle)| {
                            super::veriloga_interface::no_view_compiles(libraries, bundle, module)
                        })
                })
                .cloned()
                .collect();
            self.refresh_listed();
        }
    }

    /// What stands for each module, as Problems lists it.
    #[must_use]
    pub fn listed(&self) -> &[VerilogACollection] {
        &self.listed
    }

    /// Take again what stands for each module, from the digests as last
    /// taken. A source edited since stands as out of date until the next
    /// frame takes its digest again. What the modules of one source share,
    /// such as an error in a file each of them reads, is listed once, and a
    /// module no view compiles any more has nothing left to correct.
    fn refresh_listed(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.listed = self
            .records
            .keys()
            .filter(|key| !self.left.contains(key))
            .filter_map(|key| {
                let (_, digest, _) = self.digests.get(&key.bundle_id)?;
                let found = self.findings_at(key, *digest)?;
                Some(VerilogACollection {
                    bundle: key.bundle_id,
                    findings: not_yet_listed(found.findings, &mut seen),
                    current: found.current && !self.edited.contains(&key.bundle_id),
                })
            })
            .collect();
    }

    /// Read the findings `bundle`'s history keeps of each module's compile of
    /// the text whose digest is `digest`.
    fn take_recorded(&mut self, bundle: &ProjectSourceBundle, digest: ContentDigest) {
        let mut modules = bundle
            .qualifications()
            .iter()
            .filter(|record| record.source_closure_digest == digest)
            .map(|record| record.selected_module.clone())
            .collect::<Vec<_>>();
        modules.sort();
        modules.dedup();
        for module in modules {
            let Some(entry) = bundle.qualification_at(Some(&module), digest) else {
                continue;
            };
            let key = VerilogAModuleKey {
                bundle_id: bundle.id(),
                module: Some(module),
            };
            let record = self.record_mut(&key);
            if record
                .recorded
                .as_ref()
                .is_some_and(|recorded| recorded.sequence == entry.sequence())
            {
                continue;
            }
            record.recorded = Some(RecordedVerilogACompile {
                sequence: entry.sequence(),
                digest,
                findings: Arc::new(crate::workbench::app_state::model::recorded_findings(
                    bundle.id(),
                    entry,
                )),
                refused_a_run: refused_a_run(entry),
            });
        }
    }

    /// Where `key` of `bundle` stands.
    #[must_use]
    pub fn standing(
        &self,
        bundle: &ProjectSourceBundle,
        key: &VerilogAModuleKey,
    ) -> VerilogAModuleStanding {
        if let Some(running) = self.running.as_ref().filter(|running| running.key == *key) {
            return VerilogAModuleStanding::Compiling(running.started.elapsed());
        }
        if self.waiting.iter().any(|waiting| waiting.key == *key) {
            return VerilogAModuleStanding::Waiting;
        }
        let digest = self.digest_of(bundle);
        let record = self.record(key);
        let entry = bundle.qualification_at(key.module.as_deref(), digest);
        if let Some(compile) = record
            .and_then(|record| record.compile.as_ref())
            .filter(|compile| compile.token.closure_digest == digest)
            .filter(|_| !entry.is_some_and(refused_a_run))
        {
            let summary = compile.findings().summary();
            return match &compile.outcome {
                VerilogAModuleOutcome::Compiled(receipt) => VerilogAModuleStanding::Compiled {
                    warnings: summary.warnings,
                    notes: summary.information + summary.hints,
                    ports_differ: matches!(
                        receipt.interface,
                        Some(crate::state::VerilogAInterfaceOutcome::SchematicMismatch { .. })
                    ),
                },
                VerilogAModuleOutcome::Failed(_) => VerilogAModuleStanding::Failed {
                    errors: summary.errors.max(1),
                },
            };
        }
        if let Some(entry) = entry {
            return match entry.disposition {
                ProjectSourceQualificationDisposition::Passed => {
                    let notes = entry.findings.len().saturating_sub(entry.warning_count);
                    VerilogAModuleStanding::Compiled {
                        warnings: entry.warning_count,
                        notes,
                        ports_differ: false,
                    }
                }
                ProjectSourceQualificationDisposition::Failed => VerilogAModuleStanding::Failed {
                    errors: entry.error_count.max(1),
                },
            };
        }
        if record.is_some_and(|record| record.compile.is_some())
            || bundle.ever_qualified(key.module.as_deref())
        {
            VerilogAModuleStanding::Edited
        } else {
            VerilogAModuleStanding::NotCompiled
        }
    }

    /// The findings that stand for `key` of `bundle`: those that stopped the
    /// last run of the text as it stands, else a compile's of it, else the
    /// check's of it, else what the history keeps of a compile of it, else
    /// the last compile's of an earlier text.
    #[must_use]
    pub fn findings(
        &self,
        bundle: &ProjectSourceBundle,
        key: &VerilogAModuleKey,
    ) -> Option<VerilogAModuleFindings> {
        self.findings_at(key, self.digest_of(bundle))
    }

    /// The findings that stand for `key` while its source's text has the
    /// digest `digest`.
    fn findings_at(
        &self,
        key: &VerilogAModuleKey,
        digest: ContentDigest,
    ) -> Option<VerilogAModuleFindings> {
        let record = self.record(key)?;
        let recorded = record
            .recorded
            .as_ref()
            .filter(|recorded| recorded.digest == digest);
        let as_recorded = |recorded: &RecordedVerilogACompile| VerilogAModuleFindings {
            findings: Arc::clone(&recorded.findings),
            current: true,
        };
        if let Some(recorded) = recorded.filter(|recorded| recorded.refused_a_run) {
            return Some(as_recorded(recorded));
        }
        let compile = record.compile.as_ref();
        if let Some(compile) = compile.filter(|compile| compile.token.closure_digest == digest) {
            return Some(VerilogAModuleFindings {
                findings: Arc::clone(compile.findings()),
                current: true,
            });
        }
        if let Some((_, findings)) = record.check.as_ref().filter(|(of, _)| *of == digest) {
            return Some(VerilogAModuleFindings {
                findings: Arc::clone(findings),
                current: true,
            });
        }
        if let Some(recorded) = recorded {
            return Some(as_recorded(recorded));
        }
        compile.map(|compile| VerilogAModuleFindings {
            findings: Arc::clone(compile.findings()),
            current: false,
        })
    }

    /// Ask for a compile of `key`, from `view`. A module already waiting
    /// keeps its place; one running is compiled again once it finishes,
    /// with the text it then has.
    pub fn ask(&mut self, view: CellViewRef, key: VerilogAModuleKey) {
        if self.waiting.iter().any(|waiting| waiting.key == key) {
            return;
        }
        self.waiting.push_back(WaitingVerilogACompile { view, key });
    }

    /// Stop the compile of `key`, running or waiting. Returns whether there
    /// was one.
    pub fn cancel(&mut self, key: &VerilogAModuleKey) -> bool {
        let waited = self.waiting.len();
        self.waiting.retain(|waiting| waiting.key != *key);
        let mut cancelled = self.waiting.len() != waited;
        if let Some(running) = self.running.take_if(|running| running.key == *key) {
            running.cancellation.cancel();
            cancelled = true;
        }
        cancelled
    }

    /// Forget the sources `sources` name, deleted or moved to another owner:
    /// their compiles stop and their records go.
    pub fn forget(&mut self, sources: &[ProjectSourceId]) {
        if let Some(running) = self
            .running
            .take_if(|running| sources.contains(&running.key.bundle_id))
        {
            running.cancellation.cancel();
        }
        self.waiting
            .retain(|waiting| !sources.contains(&waiting.key.bundle_id));
        self.records
            .retain(|key, _| !sources.contains(&key.bundle_id));
        if self
            .latest
            .as_ref()
            .is_some_and(|key| sources.contains(&key.bundle_id))
        {
            self.latest = None;
        }
        self.refresh_listed();
    }

    /// Stop the compile running if its source's text is no longer the text
    /// it compiles, as after a history step put other text back. Returns the
    /// module it was compiling.
    pub fn stop_if_outdated(&mut self, sources: &ProjectSourceRegistry) -> Option<String> {
        let running = self.running.as_ref()?;
        let current = sources
            .get_bundle(running.key.bundle_id)
            .is_some_and(|bundle| bundle.closure_digest() == running.token.closure_digest);
        if current {
            return None;
        }
        let running = self.running.take()?;
        running.cancellation.cancel();
        Some(running.module_name())
    }

    /// The source of `bundle_id` changed: a compile of its old text running
    /// now is stopped, and its result would be of text that is gone. Returns
    /// the module it was compiling.
    pub fn source_changed(&mut self, bundle_id: ProjectSourceId) -> Option<String> {
        if !self.edited.contains(&bundle_id) {
            self.edited.push(bundle_id);
            self.refresh_listed();
        }
        let running = self
            .running
            .take_if(|running| running.key.bundle_id == bundle_id)?;
        running.cancellation.cancel();
        Some(running.module_name())
    }
}
