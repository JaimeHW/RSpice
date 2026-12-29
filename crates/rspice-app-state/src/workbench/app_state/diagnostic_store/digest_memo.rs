//! Each batch's live digest, reused while nothing it read has moved.
//!
//! A batch's standing is decided by digesting its inputs as they stand, and
//! four surfaces ask every frame. The digest is exact and is not free: a
//! design check's walks the configured hierarchy and digests every cellview
//! the check read. So each digest is remembered with the key of what it was
//! taken from — the [stamps](rspice_design::stamped) of the documents and
//! authorities, the library and plan revisions, and the few small values a
//! digest reads directly — and a frame whose key is the one remembered reads
//! the remembered digest. Every input a digest reads is in its key, so a
//! remembered digest is the one a recomputation would give; an input moving
//! changes the key, and the next reader recomputes.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::product::{ContentDigest, ObjectRevision, ProjectId, SimulationPlanId};
use crate::state::CellViewRef;
use crate::state::workspace::DesignProjectionKey;

use super::{DiagnosticInputs, Model, SlotFacts};

/// What one batch's digest was taken from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DigestKey {
    /// The design it is checked in, which covers every cellview, authority
    /// and binding the check's walk may read, the deck it was checked under,
    /// where a transistor's model is looked up, and the drawings the tests
    /// simulate, which are designs of their own.
    DesignCheck {
        design: DesignProjectionKey,
        deck: u64,
        models: u64,
        simulated: Vec<CellViewRef>,
        project: ProjectId,
    },
    /// A symbol's published artwork and editor metadata, which the library
    /// holds and its revision covers, and the drawing its interface contract
    /// is read from, by that drawing's stamp.
    SymbolPins {
        library: u64,
        contract: Option<u64>,
        project: ProjectId,
    },
    Dispatch {
        design: DesignProjectionKey,
        root_topology: Option<u64>,
        plan: Option<(SimulationPlanId, ObjectRevision)>,
        preflight: bool,
        project: ProjectId,
    },
    /// A run or a refused campaign member. The model catalogue has no stamp,
    /// so its key — a hash, not a digest — is read each time, as the run's
    /// own digest always read it.
    Run {
        design: DesignProjectionKey,
        retained: bool,
        plan: Option<(SimulationPlanId, ObjectRevision)>,
        options: String,
        temperature: u64,
        models: u64,
        project: ProjectId,
    },
    RuleDeck {
        deck: u64,
        project: ProjectId,
        label: String,
    },
    /// The stamps of every text the project letters, and how often the
    /// faces' coverage has been settled.
    Lettering(super::super::lettering::LetteringKey),
    Import {
        design: DesignProjectionKey,
        project: ProjectId,
    },
    /// The drawing, the sheet catalog and settings its format comes from,
    /// and the library its symbols are drawn from: all of them the design
    /// projection's key covers.
    SheetOverflow {
        design: DesignProjectionKey,
        project: ProjectId,
    },
    /// The project's stimuli, by the library's stamp, and the simulator the
    /// test writes its deck for, which decides what a line refuses.
    Stimuli {
        library: u64,
        compatibility: rspice_simulation_contract::options::SimulationCompatibility,
        source_simulator: rspice_simulation_contract::options::SourceSimulator,
        project: ProjectId,
    },
}

impl DigestKey {
    /// The key of what `inputs` reads, or `None` where it cannot be stated
    /// cheaply and exactly, which recomputes the digest every time: a design
    /// whose authorities cannot be serialized has no projection key.
    pub(super) fn of(model: &Model, facts: SlotFacts, inputs: &DiagnosticInputs) -> Option<Self> {
        let project = model.workspace.content.project.id();
        let design = || {
            model.workspace.design_projection_key(
                &model.library_manager,
                &model.workspace.content.active_view,
                &model.schematic,
            )
        };
        // What a run solves is the design its test names.
        let run_design = || model.plan_design_projection_key();
        match inputs {
            DiagnosticInputs::DesignCheck { subject } => Some(Self::DesignCheck {
                design: match model.checked_design(subject) {
                    Some(checked) => model.workspace.plan_design_projection_key(
                        checked,
                        &model.library_manager,
                        &model.workspace.content.active_view,
                        &model.schematic,
                    ),
                    None => design(),
                }?,
                deck: model.workspace.content.design_rules.stamp(),
                models: model.model_lookup_key(),
                simulated: model.simulated_cells(),
                project,
            }),
            DiagnosticInputs::LiveCheck { .. } => Some(Self::DesignCheck {
                design: design()?,
                deck: model.workspace.content.design_rules.stamp(),
                models: model.model_lookup_key(),
                simulated: Vec::new(),
                project,
            }),
            DiagnosticInputs::SymbolPins { subject } => Some(Self::SymbolPins {
                library: model.library_manager.revision(),
                contract: model.symbol_contract_stamp(subject),
                project,
            }),
            DiagnosticInputs::Dispatch => Some(Self::Dispatch {
                design: run_design()?,
                root_topology: model.drawn_topology(&model.plan_root_reference()),
                plan: model.active_plan_revision(),
                preflight: facts.preflight_report_retained,
                project,
            }),
            DiagnosticInputs::Run { run_sequence } => Some(Self::Run {
                design: run_design()?,
                retained: model
                    .simulation
                    .retained
                    .runs
                    .iter()
                    .any(|run| run.id == *run_sequence),
                plan: model.active_plan_revision(),
                options: model.sim_setup.options_block(),
                temperature: model.sim_setup.reference_pvt.temperature_celsius.to_bits(),
                models: model.model_library_manager.design_inspection_catalog_key(),
                project,
            }),
            DiagnosticInputs::CampaignMember { .. } | DiagnosticInputs::GeneratedNetlist => {
                Some(Self::Run {
                    design: run_design()?,
                    retained: false,
                    plan: model.active_plan_revision(),
                    options: model.sim_setup.options_block(),
                    temperature: model.sim_setup.reference_pvt.temperature_celsius.to_bits(),
                    models: model.model_library_manager.design_inspection_catalog_key(),
                    project,
                })
            }
            // A sentence and three stamps, digested as quickly as a key is.
            DiagnosticInputs::DesignResolution => None,
            DiagnosticInputs::RuleDeck => Some(Self::RuleDeck {
                deck: model.workspace.content.design_rules.stamp(),
                project,
                label: super::super::rule_deck::project_file_label(model),
            }),
            DiagnosticInputs::Lettering => {
                Some(Self::Lettering(super::super::lettering::inputs_key(model)))
            }
            DiagnosticInputs::Import { .. } => Some(Self::Import {
                design: design()?,
                project,
            }),
            DiagnosticInputs::SheetOverflow { .. } | DiagnosticInputs::LayoutCheck { .. } => {
                Some(Self::SheetOverflow {
                    design: design()?,
                    project,
                })
            }
            DiagnosticInputs::Stimuli => Some(Self::Stimuli {
                library: model.workspace.content.stimulus_library.stamp(),
                compatibility: model.sim_setup.options.compatibility,
                source_simulator: model.sim_setup.options.source_simulator,
                project,
            }),
        }
    }
}

/// The remembered digests, by the store key of the batch inputs they are of.
///
/// Behind a lock because the readers hold the session immutably. A clone
/// starts empty, as the pass memo does.
#[derive(Default)]
pub(super) struct DigestMemo(Mutex<HashMap<String, Remembered>>);

/// One remembered digest, and the key of what it was taken from.
type Remembered = (DigestKey, Result<ContentDigest, String>);

impl Clone for DigestMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for DigestMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DigestMemo")
    }
}

impl DigestMemo {
    pub(super) fn get(&self, slot: &str, key: &DigestKey) -> Option<Result<ContentDigest, String>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .filter(|(remembered, _)| remembered == key)
            .map(|(_, digest)| digest.clone())
    }

    pub(super) fn remember(
        &self,
        slot: String,
        key: DigestKey,
        digest: Result<ContentDigest, String>,
    ) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(slot, (key, digest));
    }

    pub(super) fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

// Count of batch digests computed rather than remembered, so a test can assert
// that a frame with no edit computes none.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static COMPUTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn count_computed() {
    COMPUTED.with(|count| count.set(count.get().wrapping_add(1)));
}

/// Batch digests computed on this thread since the last reset.
#[cfg(any(test, feature = "test-support"))]
pub fn computed_digests() -> u64 {
    COMPUTED.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_computed_digests() {
    COMPUTED.with(|count| count.set(0));
}
