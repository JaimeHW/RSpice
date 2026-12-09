//! Product object identities shared by persistence, services, and presentation.

mod identity;
mod model_sections;
mod process_corner;

pub use identity::{
    AnalysisInstanceId, ContentDigest, DatasetBinding, DatasetId, DerivedAnalysisIdentity,
    DesignVariableId, JobId, ModelSourceId, ObjectRevision, ProjectId, ResultDocumentId,
    RevisionError, RunId, SavedOutputId, SimulationCampaignId, SimulationPlanId, SpecificationId,
    TransactionId, VerificationEvidenceId, manual_deck_analysis_instance_id_from_tag,
    short_identity,
};
pub use model_sections::{FileSections, ModelSections};
pub use process_corner::ProcessCorner;
