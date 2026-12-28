//! Canonical project documents, accepted content and persistence contracts.

mod accepted;
pub use accepted::AcceptedProject;

mod execution_context;
mod file_names;
mod model_file_paths;
pub mod publication;
mod sharing;

pub use file_names::without_folders;
pub use sharing::{
    change_by_another_person, change_for_another_person, drawing_for_another_person,
    result_for_another_person,
};

pub use execution_context::{
    PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION, ProjectExecutionContext, ProjectModelLibrary,
};
pub use rspice_project_contract::*;

pub use rspice_formats::project_results as results;

pub mod registry;

mod open_view;
pub use open_view::OpenCellView;

mod workspace;
pub use workspace::{
    HardcopySourceSetPersistenceError, LibraryImage, MAX_PROJECT_HARDCOPY_SOURCE_SETS,
    MAX_PROJECT_VISUALIZATION_DOCUMENTS, PlanConfigurationError, PreparedReferences,
    ProjectConfigurationMutationError, ProjectHierarchy, ProjectReferenceTransaction,
    ProjectWorkspace, ReferenceChanges, ReferenceEdit, SimulationConfigurationError,
    StagedSheetMembership, VisualizationDocumentPersistenceError, reference_from_key,
};

mod file;
pub use file::{
    DecodedProject, FileDamage, ProjectFile, ProjectIoError, ProjectVersion, RESULTS_DID_NOT_OPEN,
    SavableProject, decode_project_text, left_out_runs_warning, serialize_project_file,
};

pub mod library_folder;
mod unsaved_library_files;
pub use unsaved_library_files::{LibraryRecord, UnsavedLibraryFile};
mod unsaved_model_edit;
pub use unsaved_model_edit::{SizeBinEdit, UnsavedModelEdit};
pub mod lifecycle;
pub mod persistence;

mod working;
pub use working::{ProjectWorkingSet, SnapshotContent, SnapshotSessions};
