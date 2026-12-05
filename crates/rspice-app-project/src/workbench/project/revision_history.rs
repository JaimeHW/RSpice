//! The project's revision journal, which the History page lists beside its
//! checkpoints: every record the project's owners keep, built when the page
//! shows and again only when what they were built from moves.
//!
//! Simulation plans, model/PDK bindings, and governed design-management
//! receipts expose their retained identities and metadata without inventing
//! missing actors, timestamps, or restoration authority.

use std::sync::Arc;

use crate::state::AnnotationJournalOrigin;
use crate::state::model_library::ModelSourceAuthority;
use crate::ui::widgets::table::{RowKey, TableState};
use crate::workbench::app_state::Model;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Times this thread built the journal's rows.
    pub static AUDIT_ROW_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Between the parts of a list in one cell.
const SEPARATOR: &str = " \u{b7} ";

/// One record of the revision journal, as the History page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectAuditRow {
    pub(crate) key: String,
    pub(crate) kind: ProjectAuditArtifactKind,
    pub(crate) revision: String,
    /// When the record was made, as a date and time; empty for a record
    /// that keeps no time.
    pub(crate) time: String,
    /// The same moment in milliseconds since the epoch, which the table
    /// sorts by.
    pub(crate) made_unix_ms: Option<u64>,
    pub(crate) actor: String,
    pub(crate) change: String,
    pub(crate) affected_evidence: String,
    pub(crate) status: String,
}

/// What the journal's rows were built from: the project revision, which
/// covers a governed change. The page builds them again when it next shows,
/// too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProjectAuditRowsSource {
    pub(crate) project_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectAuditArtifactKind {
    SimulationPlan,
    ModelOrPdk,
    Annotation,
}

/// What a History row is, which its Kind column says and its kind filter
/// picks: a checkpoint, a damaged one set aside, or a record of the journal
/// by what it records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryKind {
    Checkpoint,
    SimulationPlan,
    ModelsAndPdk,
    Annotation,
    SetAside,
}

impl HistoryKind {
    /// Every kind, in the order the kind filter offers them.
    pub const ALL: [Self; 5] = [
        Self::Checkpoint,
        Self::SimulationPlan,
        Self::ModelsAndPdk,
        Self::Annotation,
        Self::SetAside,
    ];

    /// The kind as a row's Kind column says it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Checkpoint => "Checkpoint",
            Self::SimulationPlan => "Test",
            Self::ModelsAndPdk => "Models and PDK",
            Self::Annotation => "Annotation",
            Self::SetAside => "Set aside",
        }
    }

    /// The kind as the kind filter offers it: the rows of that kind.
    pub const fn plural(self) -> &'static str {
        match self {
            Self::Checkpoint => "Checkpoints",
            Self::SimulationPlan => "Tests",
            Self::ModelsAndPdk => "Models and PDK",
            Self::Annotation => "Annotation",
            Self::SetAside => "Set aside",
        }
    }
}

impl ProjectAuditArtifactKind {
    /// The History kind a journal record of this kind is listed under.
    pub(crate) const fn history_kind(self) -> HistoryKind {
        match self {
            Self::SimulationPlan => HistoryKind::SimulationPlan,
            Self::ModelOrPdk => HistoryKind::ModelsAndPdk,
            Self::Annotation => HistoryKind::Annotation,
        }
    }

    /// What the record is, in the inspector's words.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::SimulationPlan => "Test",
            Self::ModelOrPdk => "Model or PDK",
            Self::Annotation => "Annotation",
        }
    }
}

/// The History page between frames: what its filter and kind let through,
/// its table, the journal's rows and the union of them with the checkpoints,
/// each built only when what it was built from moves.
#[derive(Debug, Clone, Default)]
pub struct HistoryPageState {
    pub(crate) filter: String,
    /// The one kind the table lists; none for every kind.
    pub(crate) kind: Option<HistoryKind>,
    /// The table's selection, sort, widths and sideways scroll.
    pub(crate) table: TableState,
    /// The table had the keyboard on its last frame.
    pub(crate) focused: bool,
    /// The pass the page last drew on: a page that was not drawn on the pass
    /// before builds its journal rows again.
    pub(crate) drawn_on: Option<u64>,
    pub(crate) rows: Arc<[ProjectAuditRow]>,
    pub(crate) rows_source: Option<ProjectAuditRowsSource>,
    /// The table's rows and what they were built from.
    pub(crate) listed: Option<(HistoryListSource, HistoryList)>,
}

/// What the table's rows were built from: the journal's rows, the catalog
/// as its fingerprint, the filter and the kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryListSource {
    pub(crate) journal: Option<ProjectAuditRowsSource>,
    pub(crate) catalog: u64,
    pub(crate) filter: String,
    pub(crate) kind: Option<HistoryKind>,
}

/// One row of the History table, newest first: a checkpoint, a damaged one
/// set aside, or a record of the journal, with what its cells say.
#[derive(Debug, Clone)]
pub(crate) struct HistoryRow {
    pub(crate) key: String,
    pub(crate) kind: HistoryKind,
    pub(crate) made_unix_ms: Option<u64>,
    pub(crate) when: String,
    pub(crate) change: String,
    pub(crate) subject: String,
    pub(crate) revision: String,
    pub(crate) pinned: bool,
    pub(crate) note: String,
    /// Why a damaged checkpoint was set aside, in a few words.
    pub(crate) status: String,
    /// The same, in a sentence that says what to do about it.
    pub(crate) detail: String,
}

/// Every row the page has and the ones its filter and kind let through, by
/// index, with their keys; and the kinds the page has rows of.
#[derive(Debug, Clone)]
pub(crate) struct HistoryList {
    pub(crate) rows: Arc<[HistoryRow]>,
    pub(crate) visible: Arc<[usize]>,
    pub(crate) keys: Arc<[RowKey]>,
    pub(crate) kinds: Arc<[HistoryKind]>,
    /// Moves whenever a row's words do, so the table reads its rows once
    /// per change rather than on every frame it is sorted.
    pub(crate) revision: u64,
}

impl HistoryList {
    pub(crate) fn row(&self, key: &str) -> Option<&HistoryRow> {
        self.rows.iter().find(|row| row.key == key)
    }
}

/// The key a damaged checkpoint's row goes by: its label, which no
/// checkpoint identity or journal key can be.
pub(crate) fn set_aside_key(label: &str) -> String {
    format!("set-aside:{label}")
}

/// The journal's rows, built again only when what they were built from has
/// moved since, or when the page shows after a pass it did not draw on.
pub(crate) fn kept_audit_rows(
    history: &mut HistoryPageState,
    model: &Model,
    pass: u64,
) -> Arc<[ProjectAuditRow]> {
    if history.drawn_on.is_none_or(|drawn| drawn + 1 < pass) {
        history.rows_source = None;
    }
    history.drawn_on = Some(pass);
    let source = ProjectAuditRowsSource {
        project_revision: model.workspace.content.project.revision().get(),
    };
    if history.rows_source != Some(source) {
        history.rows = project_audit_rows(model).into();
        history.rows_source = Some(source);
    }
    Arc::clone(&history.rows)
}

fn project_audit_rows(model: &Model) -> Vec<ProjectAuditRow> {
    #[cfg(any(test, feature = "test-support"))]
    AUDIT_ROW_BUILDS.with(|builds| builds.set(builds.get() + 1));
    let mut rows = Vec::new();
    append_simulation_plan_rows(&mut rows, model);
    append_model_and_pdk_rows(&mut rows, model);
    append_governed_rows(&mut rows, model);
    rows
}

fn append_simulation_plan_rows(rows: &mut Vec<ProjectAuditRow>, model: &Model) {
    if let Some(plan) = model.sim_setup.analysis_plan.as_ref() {
        rows.push(simulation_plan_row(
            model.sim_setup.active_plan_name().as_str(),
            plan.id().to_string(),
            plan.revision().get().to_string(),
            plan.instances().len(),
            true,
        ));
    }
    for plan in model.sim_setup.inactive_plans().iter().rev() {
        rows.push(simulation_plan_row(
            plan.name().as_str(),
            plan.id().to_string(),
            plan.revision().get().to_string(),
            plan.analysis_plan().instances().len(),
            false,
        ));
    }
}

fn simulation_plan_row(
    name: &str,
    id: String,
    revision: String,
    analysis_count: usize,
    active: bool,
) -> ProjectAuditRow {
    ProjectAuditRow {
        key: format!("simulation-plan:{id}:{revision}"),
        kind: ProjectAuditArtifactKind::SimulationPlan,
        revision,
        time: String::new(),
        made_unix_ms: None,
        actor: String::new(),
        change: name.to_owned(),
        affected_evidence: counted(analysis_count, "analysis", "analyses"),
        status: if active { "Active" } else { "Retained" }.to_owned(),
    }
}

fn append_model_and_pdk_rows(rows: &mut Vec<ProjectAuditRow>, model: &Model) {
    if let Some(binding) = model.workspace.content.project.technology_binding() {
        let digest = binding
            .source_closure()
            .iter()
            .find(|source| source.path == binding.root_source())
            .map(|source| short_text(&source.digest.to_string()))
            .unwrap_or_else(|| model.workspace.content.project.revision().get().to_string());
        rows.push(ProjectAuditRow {
            key: format!("technology-binding:{}:{}", binding.model_library(), digest),
            kind: ProjectAuditArtifactKind::ModelOrPdk,
            revision: digest,
            time: String::new(),
            made_unix_ms: None,
            actor: String::new(),
            change: format!("Attached technology {}", binding.display_label()),
            affected_evidence: [
                counted(binding.model_count(), "model", "models"),
                counted(binding.source_closure().len(), "file", "files"),
                counted(
                    binding.process_sections().len(),
                    "process section",
                    "process sections",
                ),
            ]
            .join(SEPARATOR),
            status: "Attached".to_owned(),
        });
    }

    for library in model.model_library_manager.libraries_sorted() {
        // Where the library is read from, in the words the Dependencies
        // inspector uses, and the version of its files the project recorded.
        let (revision, status): (String, &str) = match library.source_authority {
            ModelSourceAuthority::ProjectOwned { revision, .. } => {
                (revision.get().to_string(), "Project-owned")
            }
            ModelSourceAuthority::External => {
                let root_digest = library
                    .root_path
                    .as_ref()
                    .and_then(|root| {
                        library
                            .source_closure
                            .iter()
                            .find(|source| &source.path == root)
                    })
                    .map(|source| short_text(&source.digest.to_string()));
                match root_digest {
                    Some(digest) => (digest, "Linked to its file"),
                    None => (
                        "Not recorded".to_owned(),
                        "Linked to its file, not read yet",
                    ),
                }
            }
            ModelSourceAuthority::RetainedImport { digest, .. } => {
                (short_text(&digest.to_string()), "Kept as imported")
            }
            ModelSourceAuthority::BuiltIn => (
                nonempty_or(&library.version, "Built-in"),
                "Ships with RSpice",
            ),
        };
        rows.push(ProjectAuditRow {
            key: format!("model-library:{}:{revision}", library.name),
            kind: ProjectAuditArtifactKind::ModelOrPdk,
            revision,
            time: String::new(),
            made_unix_ms: None,
            actor: String::new(),
            change: if library.pdk_name.trim().is_empty() {
                format!("Model library {}", library.name)
            } else {
                format!(
                    "Model library {}{SEPARATOR}{}",
                    library.name, library.pdk_name
                )
            },
            affected_evidence: [
                counted(library.model_count(), "model", "models"),
                counted(library.corner_count(), "corner", "corners"),
                counted(library.source_closure.len(), "file", "files"),
            ]
            .join(SEPARATOR),
            status: status.to_owned(),
        });
    }
}

fn append_governed_rows(rows: &mut Vec<ProjectAuditRow>, model: &Model) {
    let management = &model.workspace.content.design_management;
    for entry in management.annotation().journal().iter().rev() {
        rows.push(ProjectAuditRow {
            key: format!("annotation-journal:{}", entry.id()),
            kind: ProjectAuditArtifactKind::Annotation,
            revision: entry.sequence().to_string(),
            time: String::new(),
            made_unix_ms: None,
            actor: String::new(),
            change: match entry.origin() {
                AnnotationJournalOrigin::ReviewedRenumbering => "Renumbered parts",
                AnnotationJournalOrigin::ManualEdit => "Renamed a part",
            }
            .to_owned(),
            affected_evidence: counted(entry.mappings().len(), "reference", "references"),
            status: "Committed".to_owned(),
        });
    }
}

fn short_text(value: &str) -> String {
    value.chars().take(10).collect()
}

fn nonempty_or(value: &str, fallback: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        fallback.to_owned()
    } else {
        value.to_owned()
    }
}

/// `count` of a thing, named in the singular for one.
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every record is listed under the kind that records it; an annotation
    /// and a hierarchy check share one.
    #[test]
    fn each_journal_record_is_listed_under_its_own_kind() {
        for (kind, listed) in [
            (
                ProjectAuditArtifactKind::SimulationPlan,
                HistoryKind::SimulationPlan,
            ),
            (
                ProjectAuditArtifactKind::ModelOrPdk,
                HistoryKind::ModelsAndPdk,
            ),
            (
                ProjectAuditArtifactKind::Annotation,
                HistoryKind::Annotation,
            ),
        ] {
            assert_eq!(kind.history_kind(), listed, "{kind:?}");
        }
    }
}
