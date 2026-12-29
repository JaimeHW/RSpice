//! Owned hardcopy inputs and authenticated native/worker source resolution.
//!
//! Capture checks identity and shape. Worker decoding also checks byte budgets,
//! the closed schema, canonical owners and transport digest before resolution.

// A prepared source is the sealed form of a whole engineering document, so
// the schematic variant is inherently far larger than the symbol or results
// ones. Exactly one exists per publication, built immediately before the run
// that consumes it, so the size the lint measures is never multiplied.
#![allow(clippy::large_enum_variant)]

use super::*;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::{
    bus::{Bus, BusTap},
    design_note::DesignNote,
    documentation_shape::DocumentationShape,
    net_label::{Junction, NetLabel},
    selection::Selection,
    sheet_values::SheetValues,
    wire::Wire,
};
use rspice_design_model::design_management::{
    DrawingSheetInheritance, DrawingSheetOwnerLogo, DrawingSheetTitleFieldId, SheetCatalog,
    SheetId, validate_project_drawing_sheet_title_field_values,
};
use rspice_formats::project_results::ProjectSimulationResults;
use rspice_hardcopy_contract::sources::source_set_size_is_printable;
use rspice_results::drawn_strip::DrawnStrip;
use rspice_vocabulary::product::{ObjectRevision, ProjectId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

const PREPARED_WORKER_SNAPSHOT_SCHEMA_VERSION: u32 = 13;

#[cfg(test)]
mod tests;

/// Owned, `Send`-safe retained-source snapshot prepared on the UI thread
/// without hashing samples, resolving symbols, or constructing semantic
/// geometry. The worker consumes it with [`Self::resolve_owned`].
pub struct PreparedRetainedHardcopyResolution {
    payload: RetainedHardcopySourceInput,
}

/// A cell the design uses below the open one, as its pages read it.
pub struct HardcopyCellDrawing {
    pub identity: HardcopySourceIdentity,
    pub schematic: rspice_design::schematic::owned::Schematic,
    /// Its sheets, each a page; none where it has no sheet of its own.
    pub sheet_catalog: Option<SheetCatalog>,
    pub stimulus_marks: std::collections::BTreeMap<u64, String>,
    /// The values a run solved for it, sheet by sheet.
    pub solved_values: Vec<SheetValues>,
}

/// Unprepared source owners captured by a host; these inputs grant no publication permission.
pub enum RetainedHardcopySourceInput {
    Schematic {
        project_id: ProjectId,
        identity: HardcopySourceIdentity,
        schematic: rspice_design::schematic::owned::Schematic,
        selection: Selection,
        library_manager: rspice_project_contract::ProjectLibraries,
        schematic_buffers:
            std::collections::HashMap<String, rspice_design::schematic::owned::Schematic>,
        sheet_catalog: Option<SheetCatalog>,
        sheet_id: Option<SheetId>,
        project_default_drawing_sheet: SchematicSheetFormat,
        project_title_block_field_values:
            std::collections::BTreeMap<DrawingSheetTitleFieldId, String>,
        project_owner_logo: Option<DrawingSheetOwnerLogo>,
        all_sheets: bool,
        scope: HardcopyScope,
        parameter_labels: SchematicParameterLabelVisibility,
        stimulus_marks: std::collections::BTreeMap<u64, String>,
        /// The cells printed after this one under [`HardcopyScope::WholeHierarchy`]; none
        /// under another scope.
        cells_below: Vec<HardcopyCellDrawing>,
        /// The values a run solved for the drawing, for each sheet printed.
        solved_values: Vec<SheetValues>,
    },
    Symbol {
        project_id: ProjectId,
        identity: HardcopySourceIdentity,
        document: SymbolDocument,
        scope: HardcopyScope,
    },
    Results {
        source_key: String,
        project_id: ProjectId,
        /// The run the sheet is of. A sheet of curves states it by its name and identity alone,
        /// since its strips name their samples themselves.
        run: HardcopyRun,
        presentation: ResultsQuickViewPresentation,
        /// What a sheet of curves draws; empty for every other sheet.
        strips: Vec<DrawnStrip>,
        scope: HardcopyScope,
    },
    /// Panes of a result document, each as the sheet that draws it has it.
    ResultPanes {
        project_id: ProjectId,
        identity: HardcopySourceIdentity,
        panes: Vec<HardcopyPane>,
        scope: HardcopyScope,
    },
    SourceSet {
        source_set: HardcopySourceSet,
        members: Vec<PreparedRetainedHardcopyResolution>,
    },
}

/// A canonical owner value keeps the worker schema closed even when an
/// application-owned type accepts omitted/defaulted fields for project-file
/// migration. Decoding must reproduce the exact JSON value; an ignored
/// unknown field, non-canonical alias, or lossy default therefore fails before
/// any source resolution begins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct CanonicalHardcopyOwner(serde_json::Value);

/// Run `work` as an owner crossing to the worker is written or read. A browser's worker is
/// another wasm instance, holding none of the page's results store segments, so its owners carry
/// the rows of each stored window they name. The desktop resolves in the process that holds the
/// segments, and its owners name them only.
fn crossing_to_the_worker<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(target_arch = "wasm32")]
    {
        rspice_formats::project_results::carrying_rows(work)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        work()
    }
}

impl CanonicalHardcopyOwner {
    fn capture<T: Serialize>(field: &'static str, owner: &T) -> Result<Self, HardcopySourceError> {
        crossing_to_the_worker(|| serde_json::to_value(owner))
            .map(Self)
            .map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "{field} cannot be serialized: {error}"
                ))
            })
    }

    fn restore<T>(self, field: &'static str) -> Result<T, HardcopySourceError>
    where
        T: DeserializeOwned + Serialize,
    {
        let owner: T =
            crossing_to_the_worker(|| serde_json::from_value(self.0.clone())).map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "{field} is invalid: {error}"
                ))
            })?;
        let canonical =
            crossing_to_the_worker(|| serde_json::to_value(&owner)).map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "{field} cannot be canonicalized: {error}"
                ))
            })?;
        if canonical != self.0 {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                "{field} contains unknown, aliased, or non-canonical fields"
            )));
        }
        Ok(owner)
    }
}

/// Exact schematic owner fields consumed by semantic hardcopy resolution.
/// Editor gestures, clipboard, viewport, history caches, and save paths never
/// cross the worker boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedSchematicOwner {
    components: Vec<Component>,
    wires: Vec<Wire>,
    buses: Vec<Bus>,
    bus_taps: Vec<BusTap>,
    junctions: Vec<Junction>,
    net_labels: Vec<NetLabel>,
    design_notes: Vec<DesignNote>,
    documentation_shapes: Vec<DocumentationShape>,
    selection: Selection,
}

impl PreparedSchematicOwner {
    fn capture(
        schematic: rspice_design::schematic::owned::Schematic,
        selection: Selection,
    ) -> Self {
        let document = schematic.into_document();
        Self {
            components: document.components,
            wires: document.wires,
            buses: document.buses,
            bus_taps: document.bus_taps,
            junctions: document.junctions,
            net_labels: document.net_labels,
            design_notes: document.design_notes,
            documentation_shapes: document.documentation_shapes,
            selection,
        }
    }

    fn restore(self) -> (rspice_design::schematic::owned::Schematic, Selection) {
        let schematic = rspice_design::schematic::owned::Schematic::from_document(
            rspice_design::schematic::document::SchematicDocument {
                components: self.components,
                wires: self.wires,
                buses: self.buses,
                bus_taps: self.bus_taps,
                junctions: self.junctions,
                net_labels: self.net_labels,
                design_notes: self.design_notes,
                documentation_shapes: self.documentation_shapes,
                ..Default::default()
            },
        );
        (schematic, self.selection)
    }
}

/// Hierarchical symbol fallback needs only ordered interface-port components
/// from each retained schematic cell, never the rest of its editor document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedSchematicInterfaceOwner {
    components: Vec<Component>,
}

impl PreparedSchematicInterfaceOwner {
    fn capture(schematic: rspice_design::schematic::owned::Schematic) -> Self {
        Self {
            components: schematic.into_document().components,
        }
    }

    fn restore(self) -> rspice_design::schematic::owned::Schematic {
        rspice_design::schematic::owned::Schematic::from_document(
            rspice_design::schematic::document::SchematicDocument {
                components: self.components,
                ..Default::default()
            },
        )
    }
}

/// A cell of the design as it crosses to the worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedCellOwner {
    identity: HardcopySourceIdentity,
    schematic: CanonicalHardcopyOwner,
    sheet_catalog: Option<CanonicalHardcopyOwner>,
    stimulus_marks: std::collections::BTreeMap<u64, String>,
    solved_values: Vec<SheetValues>,
}

impl PreparedCellOwner {
    fn capture(cell: HardcopyCellDrawing) -> Result<Self, HardcopySourceError> {
        let schematic = PreparedSchematicOwner::capture(cell.schematic, Selection::default());
        let catalog = cell.sheet_catalog.as_ref();
        Ok(Self {
            identity: cell.identity,
            schematic: CanonicalHardcopyOwner::capture("prepared cell", &schematic)?,
            sheet_catalog: catalog
                .map(|catalog| CanonicalHardcopyOwner::capture("prepared cell sheets", catalog))
                .transpose()?,
            stimulus_marks: cell.stimulus_marks,
            solved_values: cell.solved_values,
        })
    }

    fn restore(self) -> Result<HardcopyCellDrawing, HardcopySourceError> {
        let schematic = self
            .schematic
            .restore::<PreparedSchematicOwner>("prepared cell")?;
        Ok(HardcopyCellDrawing {
            identity: self.identity,
            schematic: schematic.restore().0,
            sheet_catalog: self
                .sheet_catalog
                .map(|catalog| catalog.restore::<SheetCatalog>("prepared cell sheets"))
                .transpose()?,
            stimulus_marks: self.stimulus_marks,
            solved_values: self.solved_values,
        })
    }
}

/// A pane of a result document as it crosses to the worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedPaneOwner {
    source_key: String,
    title: String,
    simulation_results: CanonicalHardcopyOwner,
    presentation: ResultsQuickViewPresentation,
    strips: Vec<DrawnStrip>,
    statements: Vec<String>,
}

impl PreparedPaneOwner {
    fn capture(pane: HardcopyPane) -> Result<Self, HardcopySourceError> {
        Ok(Self {
            source_key: pane.source_key,
            title: pane.title,
            simulation_results: capture_run(pane.run)?,
            presentation: pane.presentation,
            strips: pane.strips,
            statements: pane.statements,
        })
    }

    fn restore(self) -> Result<HardcopyPane, HardcopySourceError> {
        Ok(HardcopyPane {
            source_key: self.source_key,
            title: self.title,
            run: restore_run(self.simulation_results)?,
            presentation: self.presentation,
            strips: self.strips,
            statements: self.statements,
        })
    }
}

/// The run a page reads, as it crosses to the worker.
fn capture_run(run: HardcopyRun) -> Result<CanonicalHardcopyOwner, HardcopySourceError> {
    // A stored run is captured as references to its segments, not its samples. That
    // is safe only in-process: the native resolver reads the segment the retained run
    // keeps open, and a browser build, whose worker gets these bytes, stores no run.
    let history = capture_prepared_result_history(&[run], true);
    CanonicalHardcopyOwner::capture("prepared result history", &history)
}

fn restore_run(history: CanonicalHardcopyOwner) -> Result<HardcopyRun, HardcopySourceError> {
    let history = history.restore::<ProjectSimulationResults>("prepared result history")?;
    let runs = restore_hardcopy_runs(history)
        .map_err(HardcopySourceError::InvalidPreparedWorkerSnapshot)?;
    let [run] = <[HardcopyRun; 1]>::try_from(runs).map_err(|runs| {
        HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
            "prepared result history holds {} runs instead of one",
            runs.len()
        ))
    })?;
    Ok(run)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source-family", rename_all = "kebab-case", deny_unknown_fields)]
enum PreparedRetainedHardcopyWorkerPayload {
    Schematic {
        project_id: ProjectId,
        identity: HardcopySourceIdentity,
        schematic: CanonicalHardcopyOwner,
        library_manager: CanonicalHardcopyOwner,
        schematic_buffers: CanonicalHardcopyOwner,
        sheet_catalog: Option<CanonicalHardcopyOwner>,
        sheet_id: Option<SheetId>,
        project_default_drawing_sheet: SchematicSheetFormat,
        project_title_block_field_values:
            std::collections::BTreeMap<DrawingSheetTitleFieldId, String>,
        project_owner_logo: Option<DrawingSheetOwnerLogo>,
        all_sheets: bool,
        scope: HardcopyScope,
        parameter_labels: SchematicParameterLabelVisibility,
        stimulus_marks: std::collections::BTreeMap<u64, String>,
        cells_below: Vec<PreparedCellOwner>,
        solved_values: Vec<SheetValues>,
    },
    Symbol {
        project_id: ProjectId,
        identity: HardcopySourceIdentity,
        document: CanonicalHardcopyOwner,
        scope: HardcopyScope,
    },
    Results {
        source_key: String,
        project_id: ProjectId,
        simulation_results: CanonicalHardcopyOwner,
        presentation: ResultsQuickViewPresentation,
        strips: Vec<DrawnStrip>,
        scope: HardcopyScope,
    },
    ResultPanes {
        project_id: ProjectId,
        identity: HardcopySourceIdentity,
        panes: Vec<PreparedPaneOwner>,
        scope: HardcopyScope,
    },
    SourceSet {
        source_set: HardcopySourceSet,
        members: Vec<PreparedRetainedHardcopyWorkerPayload>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedRetainedHardcopyWorkerSnapshot {
    schema_version: u32,
    payload: PreparedRetainedHardcopyWorkerPayload,
    transport_digest: ContentDigest,
}

#[derive(Serialize)]
struct PreparedRetainedHardcopyWorkerDigestMaterial<'a> {
    schema_version: u32,
    payload: &'a serde_json::Value,
}

// Native capture and transport decoding enforce the same metadata shape.
macro_rules! validate_prepared_shape {
    ($payload:expr, $nested:expr) => {{
        match $payload {
            Self::Schematic {
                project_id,
                identity,
                sheet_catalog,
                sheet_id,
                project_default_drawing_sheet,
                project_title_block_field_values,
                all_sheets,
                scope,
                cells_below,
                ..
            } => {
                validate_project_source_identity(*project_id, identity, "cell-view")?;
                for cell in cells_below {
                    validate_project_source_identity(*project_id, &cell.identity, "cell-view")?;
                }
                if !cells_below.is_empty() && *scope != HardcopyScope::WholeHierarchy {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "only the whole hierarchy prints the cells below a drawing".to_owned(),
                    ));
                }
                validate_project_drawing_sheet_title_field_values(project_title_block_field_values)
                    .map_err(|error| {
                        HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string())
                    })?;
                project_default_drawing_sheet.validate().map_err(|error| {
                    HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string())
                })?;
                if project_default_drawing_sheet.inheritance
                    != DrawingSheetInheritance::ProjectDefault
                {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "prepared schematic project default has non-default inheritance".to_owned(),
                    ));
                }
                match (*all_sheets, sheet_catalog.is_some(), *sheet_id, scope) {
                    (
                        true,
                        true,
                        None,
                        HardcopyScope::AllSheetsOrPanes | HardcopyScope::WholeHierarchy,
                    )
                    | (false, true, Some(_), HardcopyScope::CurrentSheet)
                    | (
                        false,
                        false,
                        None,
                        HardcopyScope::Selection
                        | HardcopyScope::CurrentSheet
                        | HardcopyScope::ActiveDocument
                        | HardcopyScope::WholeHierarchy,
                    )
                    | (
                        false,
                        true,
                        None,
                        HardcopyScope::Selection | HardcopyScope::ActiveDocument,
                    ) => {}
                    _ => {
                        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                            "schematic sheet selection and scope are inconsistent".to_owned(),
                        ));
                    }
                }
            }
            Self::Symbol {
                project_id,
                identity,
                scope,
                ..
            } => {
                validate_project_source_identity(*project_id, identity, "cell-view")?;
                if !matches!(scope, HardcopyScope::ActiveDocument) {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "symbol worker source has an unsupported scope".to_owned(),
                    ));
                }
            }
            Self::Results {
                source_key,
                project_id,
                presentation,
                scope,
                ..
            } => {
                validate_label("prepared result source key", source_key, SOURCE_KEY_LIMIT)?;
                presentation.validate()?;
                if !matches!(
                    scope,
                    HardcopyScope::ActivePlotDocument | HardcopyScope::ActiveDocument
                ) {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "result worker source has an unsupported scope".to_owned(),
                    ));
                }
                require_project_source_prefix(*project_id, source_key, "result-dataset")?;
            }
            Self::ResultPanes {
                project_id,
                identity,
                panes,
                scope,
            } => {
                validate_project_source_identity(*project_id, identity, "result-document")?;
                for pane in panes {
                    validate_label("prepared pane key", &pane.source_key, SOURCE_KEY_LIMIT)?;
                    validate_label("prepared pane title", &pane.title, DISPLAY_NAME_LIMIT)?;
                    require_project_source_prefix(
                        *project_id,
                        &pane.source_key,
                        "result-document",
                    )?;
                    pane.presentation.validate()?;
                }
                let consistent = match scope {
                    HardcopyScope::ActivePlotDocument | HardcopyScope::ActiveDocument => {
                        panes.len() == 1
                    }
                    HardcopyScope::AllSheetsOrPanes => source_set_size_is_printable(panes.len()),
                    _ => false,
                };
                if !consistent {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "the panes of a result document and their scope are inconsistent"
                            .to_owned(),
                    ));
                }
            }
            Self::SourceSet {
                source_set,
                members,
            } => {
                if $nested {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "prepared source sets cannot nest".to_owned(),
                    ));
                }
                source_set.validate()?;
                if members.len() != source_set.members().len()
                    || !source_set_size_is_printable(members.len())
                {
                    return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                        "prepared source-set members do not match its governed definition"
                            .to_owned(),
                    ));
                }
                for member in members {
                    member.validate_shape(true)?;
                }
            }
        }
        Ok(())
    }};
}

impl RetainedHardcopySourceInput {
    fn validate_shape(&self, nested: bool) -> Result<(), HardcopySourceError> {
        validate_prepared_shape!(self, nested)
    }

    fn validate_owner_bindings(&self) -> Result<(), HardcopySourceError> {
        match self {
            Self::Schematic {
                project_id,
                identity,
                sheet_catalog,
                sheet_id,
                cells_below,
                ..
            } => {
                for cell in cells_below {
                    validate_prepared_base_design_identity(*project_id, &cell.identity)?;
                }
                validate_prepared_schematic_identity(
                    *project_id,
                    identity,
                    sheet_catalog.as_ref(),
                    *sheet_id,
                )
            }
            Self::Symbol {
                project_id,
                identity,
                ..
            } => validate_prepared_base_design_identity(*project_id, identity),
            Self::Results {
                source_key,
                project_id,
                run,
                presentation,
                strips,
                ..
            } => {
                validate_prepared_result_history(source_key, *project_id, run, presentation, strips)
            }
            Self::ResultPanes { panes, .. } => panes.iter().try_for_each(|pane| {
                validate_prepared_sheet(&pane.run, &pane.presentation, &pane.strips)
            }),
            // Exact source-set identities include sample digests. The existing
            // resolver checks them after each member resolves, off the UI thread.
            Self::SourceSet { .. } => Ok(()),
        }
    }
}

impl PreparedRetainedHardcopyWorkerSnapshot {
    fn capture(prepared: PreparedRetainedHardcopyResolution) -> Result<Self, HardcopySourceError> {
        let payload = PreparedRetainedHardcopyWorkerPayload::capture(prepared.payload)?;
        let mut snapshot = Self {
            schema_version: PREPARED_WORKER_SNAPSHOT_SCHEMA_VERSION,
            payload,
            transport_digest: ContentDigest::from_bytes([0; 32]),
        };
        snapshot.validate_shape()?;
        snapshot.transport_digest = snapshot.compute_transport_digest()?;
        Ok(snapshot)
    }

    fn compute_transport_digest(&self) -> Result<ContentDigest, HardcopySourceError> {
        // Authenticate the canonical JSON value that crosses the worker
        // boundary. Hashing the typed payload directly let randomized map
        // iteration leak into serialization order; a valid snapshot could
        // then reject itself after JSON round-trip. `serde_json::Map` gives
        // the value a stable key order while preserving exact scalar values.
        let payload = serde_json::to_value(&self.payload)
            .map_err(|error| HardcopySourceError::Serialization(error.to_string()))?;
        canonical_digest(
            b"rspice-prepared-hardcopy-worker-snapshot-v2",
            &PreparedRetainedHardcopyWorkerDigestMaterial {
                schema_version: self.schema_version,
                payload: &payload,
            },
        )
    }

    fn validate(&self) -> Result<(), HardcopySourceError> {
        self.validate_shape()?;
        let actual = self.compute_transport_digest()?;
        if actual != self.transport_digest {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                "transport digest does not authenticate the prepared owner snapshot (expected {}, computed {})",
                self.transport_digest, actual
            )));
        }
        Ok(())
    }

    fn validate_shape(&self) -> Result<(), HardcopySourceError> {
        if self.schema_version != PREPARED_WORKER_SNAPSHOT_SCHEMA_VERSION {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                "unsupported schema version {}",
                self.schema_version
            )));
        }
        self.payload.validate_shape(false)
    }

    fn into_prepared(self) -> Result<PreparedRetainedHardcopyResolution, HardcopySourceError> {
        self.validate()?;
        Ok(PreparedRetainedHardcopyResolution {
            payload: self.payload.restore()?,
        })
    }
}

impl PreparedRetainedHardcopyWorkerPayload {
    fn capture(payload: RetainedHardcopySourceInput) -> Result<Self, HardcopySourceError> {
        Ok(match payload {
            RetainedHardcopySourceInput::Schematic {
                project_id,
                identity,
                schematic,
                selection,
                library_manager,
                schematic_buffers,
                sheet_catalog,
                sheet_id,
                project_default_drawing_sheet,
                project_title_block_field_values,
                project_owner_logo,
                all_sheets,
                scope,
                parameter_labels,
                stimulus_marks,
                cells_below,
                solved_values,
            } => {
                let schematic = PreparedSchematicOwner::capture(schematic, selection);
                let mut library_manager = library_manager;
                library_manager.selected_library = None;
                library_manager.selected_cell = None;
                library_manager.selected_view = None;
                let schematic_buffers = schematic_buffers
                    .into_iter()
                    .map(|(key, schematic)| {
                        (key, PreparedSchematicInterfaceOwner::capture(schematic))
                    })
                    .collect::<std::collections::BTreeMap<_, _>>();
                Self::Schematic {
                    project_id,
                    identity,
                    schematic: CanonicalHardcopyOwner::capture("prepared schematic", &schematic)?,
                    library_manager: CanonicalHardcopyOwner::capture(
                        "prepared symbol library",
                        &library_manager,
                    )?,
                    schematic_buffers: CanonicalHardcopyOwner::capture(
                        "prepared schematic symbol buffers",
                        &schematic_buffers,
                    )?,
                    sheet_catalog: sheet_catalog
                        .as_ref()
                        .map(|catalog| {
                            CanonicalHardcopyOwner::capture("prepared sheet catalog", catalog)
                        })
                        .transpose()?,
                    sheet_id,
                    project_default_drawing_sheet,
                    project_title_block_field_values,
                    project_owner_logo,
                    all_sheets,
                    scope,
                    parameter_labels,
                    stimulus_marks,
                    cells_below: cells_below
                        .into_iter()
                        .map(PreparedCellOwner::capture)
                        .collect::<Result<_, _>>()?,
                    solved_values,
                }
            }
            RetainedHardcopySourceInput::Symbol {
                project_id,
                identity,
                document,
                scope,
            } => Self::Symbol {
                project_id,
                identity,
                document: CanonicalHardcopyOwner::capture("prepared symbol document", &document)?,
                scope,
            },
            RetainedHardcopySourceInput::Results {
                source_key,
                project_id,
                run,
                presentation,
                strips,
                scope,
            } => Self::Results {
                source_key,
                project_id,
                simulation_results: capture_run(run)?,
                presentation,
                strips,
                scope,
            },
            RetainedHardcopySourceInput::ResultPanes {
                project_id,
                identity,
                panes,
                scope,
            } => Self::ResultPanes {
                project_id,
                identity,
                panes: panes
                    .into_iter()
                    .map(PreparedPaneOwner::capture)
                    .collect::<Result<_, _>>()?,
                scope,
            },
            RetainedHardcopySourceInput::SourceSet {
                source_set,
                members,
            } => Self::SourceSet {
                source_set,
                members: members
                    .into_iter()
                    .map(|member| Self::capture(member.payload))
                    .collect::<Result<Vec<_>, _>>()?,
            },
        })
    }

    fn validate_shape(&self, nested: bool) -> Result<(), HardcopySourceError> {
        validate_prepared_shape!(self, nested)
    }

    fn restore(self) -> Result<RetainedHardcopySourceInput, HardcopySourceError> {
        self.validate_shape(false)?;
        let restored = match self {
            Self::Schematic {
                project_id,
                identity,
                schematic,
                library_manager,
                schematic_buffers,
                sheet_catalog,
                sheet_id,
                project_default_drawing_sheet,
                project_title_block_field_values,
                project_owner_logo,
                all_sheets,
                scope,
                parameter_labels,
                stimulus_marks,
                cells_below,
                solved_values,
            } => {
                let (schematic, selection) = schematic
                    .restore::<PreparedSchematicOwner>("prepared schematic")?
                    .restore();
                let library_manager = library_manager
                    .restore::<rspice_project_contract::ProjectLibraries>(
                        "prepared symbol library",
                    )?;
                let schematic_buffers = schematic_buffers
                    .restore::<std::collections::BTreeMap<String, PreparedSchematicInterfaceOwner>>(
                        "prepared schematic symbol buffers",
                    )?
                    .into_iter()
                    .map(|(key, schematic)| (key, schematic.restore()))
                    .collect::<std::collections::HashMap<_, _>>();
                let sheet_catalog = sheet_catalog
                    .map(|catalog| catalog.restore::<SheetCatalog>("prepared sheet catalog"))
                    .transpose()?;
                validate_prepared_schematic_identity(
                    project_id,
                    &identity,
                    sheet_catalog.as_ref(),
                    sheet_id,
                )?;
                let cells_below = cells_below
                    .into_iter()
                    .map(PreparedCellOwner::restore)
                    .collect::<Result<Vec<_>, _>>()?;
                for cell in &cells_below {
                    validate_prepared_base_design_identity(project_id, &cell.identity)?;
                }
                RetainedHardcopySourceInput::Schematic {
                    project_id,
                    identity,
                    schematic,
                    selection,
                    library_manager,
                    schematic_buffers,
                    sheet_catalog,
                    sheet_id,
                    project_default_drawing_sheet,
                    project_title_block_field_values,
                    project_owner_logo,
                    all_sheets,
                    scope,
                    parameter_labels,
                    stimulus_marks,
                    cells_below,
                    solved_values,
                }
            }
            Self::Symbol {
                project_id,
                identity,
                document,
                scope,
            } => {
                validate_prepared_base_design_identity(project_id, &identity)?;
                RetainedHardcopySourceInput::Symbol {
                    project_id,
                    identity,
                    document: document.restore::<SymbolDocument>("prepared symbol document")?,
                    scope,
                }
            }
            Self::Results {
                source_key,
                project_id,
                simulation_results,
                presentation,
                strips,
                scope,
            } => {
                let run = restore_run(simulation_results)?;
                validate_prepared_result_history(
                    &source_key,
                    project_id,
                    &run,
                    &presentation,
                    &strips,
                )?;
                RetainedHardcopySourceInput::Results {
                    source_key,
                    project_id,
                    run,
                    presentation,
                    strips,
                    scope,
                }
            }
            Self::ResultPanes {
                project_id,
                identity,
                panes,
                scope,
            } => {
                let panes = panes
                    .into_iter()
                    .map(PreparedPaneOwner::restore)
                    .collect::<Result<Vec<_>, _>>()?;
                let restored = RetainedHardcopySourceInput::ResultPanes {
                    project_id,
                    identity,
                    panes,
                    scope,
                };
                restored.validate_owner_bindings()?;
                restored
            }
            Self::SourceSet {
                source_set,
                members,
            } => {
                let members = members
                    .into_iter()
                    .map(|member| {
                        member
                            .restore()
                            .map(|payload| PreparedRetainedHardcopyResolution { payload })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                validate_prepared_source_set_members(&source_set, &members)?;
                RetainedHardcopySourceInput::SourceSet {
                    source_set,
                    members,
                }
            }
        };
        Ok(restored)
    }
}

fn validate_prepared_result_history(
    source_key: &str,
    project_id: ProjectId,
    run: &HardcopyRun,
    presentation: &ResultsQuickViewPresentation,
    strips: &[DrawnStrip],
) -> Result<(), HardcopySourceError> {
    validate_prepared_sheet(run, presentation, strips)?;
    let expected_key = format!(
        "project:{}:result-dataset:{}",
        project_id.as_uuid(),
        run.dataset_id
    );
    if source_key != expected_key {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
            "result dataset identity does not match its source key".to_owned(),
        ));
    }
    Ok(())
}

/// A results sheet as captured: what its strips draw, or the one analysis it reads.
fn validate_prepared_sheet(
    run: &HardcopyRun,
    presentation: &ResultsQuickViewPresentation,
    strips: &[DrawnStrip],
) -> Result<(), HardcopySourceError> {
    presentation.validate()?;
    for strip in strips {
        validate_drawn_strip(strip)?;
    }
    // A sheet of curves is what its strips draw; one that hands over none is of one analysis.
    let curves =
        rspice_results::result_presentation::viewer_prints_its_strips(presentation.viewer());
    let has_exact_shape =
        run.analyses.len() == usize::from(strips.is_empty()) && !(curves && strips.is_empty());
    if !has_exact_shape {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
            "prepared result history has an analysis count incompatible with its Results viewer"
                .to_owned(),
        ));
    }
    Ok(())
}

/// A strip a page can be made of: a window that spans something, and curves whose samples pair.
fn validate_drawn_strip(strip: &DrawnStrip) -> Result<(), HardcopySourceError> {
    let (low, high) = strip.abscissa.window;
    if !(low.is_finite() && high.is_finite() && low < high) {
        return Err(HardcopySourceError::InvalidResultRange);
    }
    validate_name("strip title", &strip.title)?;
    match strip.curves().find(|curve| curve.x.len() != curve.y.len()) {
        Some(curve) => Err(HardcopySourceError::InvalidRetainedWaveform(
            curve.label.clone(),
        )),
        None => Ok(()),
    }
}

fn capture_prepared_result_history(
    runs: &[HardcopyRun],
    select_first: bool,
) -> ProjectSimulationResults {
    use rspice_formats::project_results::{
        ProjectSimulationResultsData, ProjectSimulationRun, ProjectWaveformData,
    };

    let active_run = select_first.then(|| runs.first()).flatten();
    ProjectSimulationResultsData {
        runs: runs
            .iter()
            .map(|run| {
                ProjectSimulationRun::from_run(run, |waveform: &HardcopyWaveform| {
                    ProjectWaveformData::from_waveform(
                        &waveform.data,
                        waveform.color.clone(),
                        waveform.visible,
                    )
                })
            })
            .collect(),
        next_run_id: runs.iter().map(|run| run.id).max().unwrap_or(0),
        active_run_stable_id: active_run.map(|run| run.run_id),
        active_dataset_id: active_run.map(|run| run.dataset_id),
        active_analysis_sequence: active_run
            .and_then(|run| run.analyses.first())
            .map(|analysis| analysis.id),
        ..ProjectSimulationResultsData::default()
    }
    .into()
}

fn require_project_source_prefix<'a>(
    project_id: ProjectId,
    source_key: &'a str,
    family: &'static str,
) -> Result<&'a str, HardcopySourceError> {
    let prefix = format!("project:{}:{family}:", project_id.as_uuid());
    source_key
        .strip_prefix(&prefix)
        .filter(|tail| !tail.is_empty())
        .ok_or_else(|| {
            HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                "{family} source key does not belong to its captured project"
            ))
        })
}

fn validate_project_source_identity(
    project_id: ProjectId,
    identity: &HardcopySourceIdentity,
    family: &'static str,
) -> Result<(), HardcopySourceError> {
    identity.validate()?;
    validate_label(
        "prepared source key",
        &identity.source_key,
        SOURCE_KEY_LIMIT,
    )?;
    validate_label(
        "prepared source display name",
        &identity.display_name,
        DISPLAY_NAME_LIMIT,
    )?;
    require_project_source_prefix(project_id, &identity.source_key, family)?;
    Ok(())
}

fn prepared_base_design_document_id(
    project_id: ProjectId,
    view_key: &str,
) -> Result<HardcopyDocumentId, HardcopySourceError> {
    let mut identity_material = b"rspice-cell-view-hardcopy-v1:".to_vec();
    identity_material.extend_from_slice(view_key.as_bytes());
    HardcopyDocumentId::try_from_uuid(Uuid::new_v5(&project_id.as_uuid(), &identity_material))
        .map_err(|error| HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string()))
}

fn validate_prepared_base_design_identity(
    project_id: ProjectId,
    identity: &HardcopySourceIdentity,
) -> Result<(), HardcopySourceError> {
    let view_key = require_project_source_prefix(project_id, &identity.source_key, "cell-view")?;
    if view_key.contains(":sheet:") {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
            "base design source unexpectedly names a sheet".to_owned(),
        ));
    }
    let expected = prepared_base_design_document_id(project_id, view_key)?;
    if identity.document_id != expected {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
            "design document identity is not derived from its project and cell view".to_owned(),
        ));
    }
    Ok(())
}

fn validate_prepared_schematic_identity(
    project_id: ProjectId,
    identity: &HardcopySourceIdentity,
    sheet_catalog: Option<&SheetCatalog>,
    sheet_id: Option<SheetId>,
) -> Result<(), HardcopySourceError> {
    let qualified = require_project_source_prefix(project_id, &identity.source_key, "cell-view")?;
    match sheet_id {
        None => validate_prepared_base_design_identity(project_id, identity),
        Some(sheet_id) => {
            let suffix = format!(":sheet:{sheet_id}");
            let view_key = qualified.strip_suffix(&suffix).ok_or_else(|| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(
                    "schematic sheet identity does not match its source key".to_owned(),
                )
            })?;
            if view_key.is_empty() {
                return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                    "schematic sheet source has an empty cell-view key".to_owned(),
                ));
            }
            let catalog = sheet_catalog.ok_or_else(|| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(
                    "schematic sheet source has no governed catalog".to_owned(),
                )
            })?;
            catalog.validate().map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string())
            })?;
            let sheet = catalog.find(sheet_id).ok_or_else(|| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "schematic sheet {sheet_id} is absent from its governed catalog"
                ))
            })?;
            let base_document_id = prepared_base_design_document_id(project_id, view_key)?;
            let mut identity_material = b"rspice-hardcopy-schematic-sheet-v1:".to_vec();
            identity_material.extend_from_slice(sheet_id.as_uuid().as_bytes());
            let expected_document_id = HardcopyDocumentId::try_from_uuid(Uuid::new_v5(
                &base_document_id.as_uuid(),
                &identity_material,
            ))
            .map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string())
            })?;
            let expected_revision = ObjectRevision::new(sheet.revision()).map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string())
            })?;
            if identity.document_id != expected_document_id
                || identity.revision != expected_revision
            {
                return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                    "schematic sheet document identity or revision is stale".to_owned(),
                ));
            }
            Ok(())
        }
    }
}

fn prepared_payload_identity(
    prepared: &PreparedRetainedHardcopyResolution,
) -> Result<(HardcopySourceIdentity, HardcopyScope), HardcopySourceError> {
    match &prepared.payload {
        RetainedHardcopySourceInput::Schematic {
            identity, scope, ..
        }
        | RetainedHardcopySourceInput::Symbol {
            identity, scope, ..
        }
        | RetainedHardcopySourceInput::ResultPanes {
            identity, scope, ..
        } => Ok((identity.clone(), scope.clone())),
        RetainedHardcopySourceInput::Results {
            source_key,
            project_id,
            run,
            presentation,
            strips,
            scope,
        } => {
            if !strips.is_empty() {
                let viewer = presentation.viewer();
                return Ok((
                    results_strips_identity(source_key, *project_id, run, viewer, strips)?,
                    scope.clone(),
                ));
            }
            let analysis = run.analyses.first().ok_or_else(|| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(
                    "prepared result lost its analysis".to_owned(),
                )
            })?;
            Ok((
                results_quick_view_identity(
                    source_key,
                    *project_id,
                    presentation.viewer(),
                    run,
                    analysis,
                )?,
                scope.clone(),
            ))
        }
        RetainedHardcopySourceInput::SourceSet { .. } => {
            Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                "prepared source sets cannot nest".to_owned(),
            ))
        }
    }
}

fn validate_prepared_source_set_members(
    source_set: &HardcopySourceSet,
    members: &[PreparedRetainedHardcopyResolution],
) -> Result<(), HardcopySourceError> {
    source_set.validate()?;
    if source_set.members().len() != members.len() {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
            "prepared source-set member count changed during transfer".to_owned(),
        ));
    }
    for (expected, prepared) in source_set.members().iter().zip(members) {
        let (identity, scope) = prepared_payload_identity(prepared)?;
        if identity.source_key != expected.source_key()
            || identity.display_name != expected.display_name()
            || identity.document_id != expected.document_id()
            || identity.revision != expected.revision()
            || &scope != expected.scope()
        {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                "prepared source-set member `{}` is stale or belongs to another owner",
                expected.source_key()
            )));
        }
    }
    Ok(())
}

impl PreparedRetainedHardcopyResolution {
    /// Check source ownership and metadata without hashing samples or resolving
    /// geometry. Full content authentication remains at decode/resolution; this
    /// capture grants no permission to publish.
    pub fn try_capture(payload: RetainedHardcopySourceInput) -> Result<Self, HardcopySourceError> {
        payload.validate_shape(false)?;
        payload.validate_owner_bindings()?;
        Ok(Self { payload })
    }

    fn validate_shape(&self, nested: bool) -> Result<(), HardcopySourceError> {
        self.payload.validate_shape(nested)
    }

    /// The same source with the project's owner logo taken out of a
    /// schematic's title block, so its owner cell letters as a project
    /// without one does, and the logo taken; `None` where the source carried
    /// none.
    pub fn without_owner_logo(mut self) -> (Self, Option<DrawingSheetOwnerLogo>) {
        let logo = match &mut self.payload {
            RetainedHardcopySourceInput::Schematic {
                project_owner_logo, ..
            } => project_owner_logo.take(),
            _ => None,
        };
        (self, logo)
    }

    /// Serialize the exact prepared owner snapshot for a browser dedicated
    /// worker. Consuming `self` avoids cloning large retained result arrays.
    /// The returned bytes are bounded and authenticated as one atomic unit.
    pub fn into_worker_snapshot_json(self) -> Result<Vec<u8>, HardcopySourceError> {
        let snapshot = PreparedRetainedHardcopyWorkerSnapshot::capture(self)?;
        let bytes = serde_json::to_vec(&snapshot)
            .map_err(|error| HardcopySourceError::Serialization(error.to_string()))?;
        #[cfg(test)]
        {
            let decoded: PreparedRetainedHardcopyWorkerSnapshot = serde_json::from_slice(&bytes)
                .map_err(|error| {
                    HardcopySourceError::Serialization(format!(
                        "fresh worker snapshot cannot decode itself: {error}"
                    ))
                })?;
            let actual = decoded.compute_transport_digest()?;
            if actual != snapshot.transport_digest {
                let before = serde_json::to_value(&snapshot.payload)
                    .map_err(|error| HardcopySourceError::Serialization(error.to_string()))?;
                let after = serde_json::to_value(&decoded.payload)
                    .map_err(|error| HardcopySourceError::Serialization(error.to_string()))?;
                return Err(HardcopySourceError::Serialization(format!(
                    "fresh worker snapshot changed during JSON round-trip at {}",
                    first_json_difference(&before, &after, "$"),
                )));
            }
        }
        if bytes.len() > MAX_WORKER_SNAPSHOT_BYTES {
            return Err(HardcopySourceError::PreparedWorkerSnapshotTooLarge(
                bytes.len(),
            ));
        }
        Ok(bytes)
    }

    /// Deserialize a dedicated-worker request only after its byte boundary,
    /// closed schema, transport digest, owner schemas, and source identities
    /// all validate. No partially restored source can escape on failure.
    pub fn from_worker_snapshot_json(bytes: &[u8]) -> Result<Self, HardcopySourceError> {
        if bytes.len() > MAX_WORKER_SNAPSHOT_BYTES {
            return Err(HardcopySourceError::PreparedWorkerSnapshotTooLarge(
                bytes.len(),
            ));
        }
        if bytes.is_empty() {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                "worker request is empty".to_owned(),
            ));
        }
        let snapshot: PreparedRetainedHardcopyWorkerSnapshot = serde_json::from_slice(bytes)
            .map_err(|error| {
                HardcopySourceError::InvalidPreparedWorkerSnapshot(error.to_string())
            })?;
        snapshot.into_prepared()
    }

    pub fn resolve_owned(self) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
        match self.payload {
            RetainedHardcopySourceInput::Schematic {
                project_id: _,
                identity,
                schematic,
                selection,
                library_manager,
                schematic_buffers,
                sheet_catalog,
                sheet_id,
                project_default_drawing_sheet,
                project_title_block_field_values,
                project_owner_logo,
                all_sheets,
                scope,
                parameter_labels,
                stimulus_marks,
                cells_below,
                solved_values,
            } => {
                let resolver = rspice_design::symbol_resolver::SymbolResolver::new(
                    library_manager.catalog(),
                    &schematic_buffers,
                );
                // A cell whole: each of its sheets, or its one drawing.
                let whole_cell = |cell: HardcopyCellDrawing, pages_before: u32| match &cell
                    .sheet_catalog
                {
                    Some(catalog) => {
                        resolve_all_schematic_sheets(SchematicSheetSetHardcopySource {
                            identity: cell.identity,
                            schematic: &cell.schematic,
                            expected_topology_version: cell.schematic.topology_version(),
                            symbol_resolver: Some(&resolver),
                            sheet_catalog: catalog,
                            project_default_drawing_sheet: &project_default_drawing_sheet,
                            project_title_block_field_values: &project_title_block_field_values,
                            project_owner_logo: project_owner_logo.as_ref(),
                            parameter_labels,
                            stimulus_marks: cell.stimulus_marks,
                            pages_before,
                            solved_values: cell.solved_values,
                        })
                    }
                    None => resolve_schematic_source(SchematicHardcopySource {
                        identity: cell.identity,
                        schematic: &cell.schematic,
                        selection: None,
                        expected_topology_version: cell.schematic.topology_version(),
                        symbol_resolver: Some(&resolver),
                        sheet_catalog: None,
                        sheet_id: None,
                        project_default_drawing_sheet: Some(&project_default_drawing_sheet),
                        project_title_block_field_values: Some(&project_title_block_field_values),
                        project_owner_logo: project_owner_logo.as_ref(),
                        scope: HardcopyScope::CurrentSheet,
                        parameter_labels,
                        stimulus_marks: cell.stimulus_marks,
                        pages_before,
                        solved_values: cell.solved_values.into_iter().next(),
                    }),
                };
                let whole_hierarchy = scope == HardcopyScope::WholeHierarchy;
                if all_sheets || whole_hierarchy {
                    let open = HardcopyCellDrawing {
                        identity: identity.clone(),
                        schematic,
                        sheet_catalog,
                        stimulus_marks,
                        solved_values,
                    };
                    if !whole_hierarchy {
                        return whole_cell(open, 0);
                    }
                    let mut pages = Vec::new();
                    for cell in std::iter::once(open).chain(cells_below) {
                        let before = u32::try_from(pages.len())
                            .map_err(|_| HardcopySourceError::CoordinateOverflow)?;
                        let cell = whole_cell(cell, before)?;
                        pages.extend(cell.into_pages(&HardcopyScope::CurrentSheet)?);
                    }
                    let design = (identity.document_id, identity.revision);
                    let mut identity = identity;
                    identity.display_name = compact_display(
                        &format!("{} · All cells", identity.display_name),
                        "All cells",
                    );
                    return result_documents::join_pages(identity, &design, scope, pages);
                }
                resolve_schematic_source(SchematicHardcopySource {
                    identity,
                    schematic: &schematic,
                    selection: SchematicHardcopySelection::capture(&selection, &scope),
                    expected_topology_version: schematic.topology_version(),
                    symbol_resolver: Some(&resolver),
                    sheet_catalog: sheet_catalog.as_ref(),
                    sheet_id,
                    project_default_drawing_sheet: Some(&project_default_drawing_sheet),
                    project_title_block_field_values: Some(&project_title_block_field_values),
                    project_owner_logo: project_owner_logo.as_ref(),
                    scope,
                    parameter_labels,
                    stimulus_marks,
                    pages_before: 0,
                    solved_values: solved_values.into_iter().next(),
                })
            }
            RetainedHardcopySourceInput::Symbol {
                project_id: _,
                identity,
                document,
                scope,
            } => resolve_symbol_document(identity, document, scope),
            RetainedHardcopySourceInput::Results {
                source_key,
                project_id,
                run,
                presentation,
                strips,
                scope,
            } => resolve_results_sheet(source_key, project_id, scope, &run, &presentation, &strips),
            RetainedHardcopySourceInput::ResultPanes {
                project_id,
                identity,
                panes,
                scope,
            } => resolve_result_panes(identity, project_id, panes, scope),
            RetainedHardcopySourceInput::SourceSet {
                source_set,
                members,
            } => {
                let mut members = members.into_iter();
                resolve_hardcopy_source_set_with(&source_set, |_| {
                    members
                        .next()
                        .ok_or_else(|| {
                            HardcopySourceError::InvalidSourceSet(
                                "prepared source set lost an ordered member".to_owned(),
                            )
                        })?
                        .resolve_owned()
                })
            }
        }
    }
}

#[cfg(test)]
fn first_json_difference(
    before: &serde_json::Value,
    after: &serde_json::Value,
    path: &str,
) -> String {
    if before == after {
        return "no structural difference".to_owned();
    }
    match (before, after) {
        (serde_json::Value::Object(before), serde_json::Value::Object(after)) => {
            for key in before.keys().chain(after.keys()) {
                match (before.get(key), after.get(key)) {
                    (Some(before), Some(after)) if before != after => {
                        return first_json_difference(before, after, &format!("{path}.{key}"));
                    }
                    (Some(_), None) => return format!("{path}.{key} (removed)"),
                    (None, Some(_)) => return format!("{path}.{key} (added)"),
                    _ => {}
                }
            }
        }
        (serde_json::Value::Array(before), serde_json::Value::Array(after)) => {
            if before.len() != after.len() {
                return format!("{path}.length ({} -> {})", before.len(), after.len());
            }
            for (index, (before, after)) in before.iter().zip(after).enumerate() {
                if before != after {
                    return first_json_difference(before, after, &format!("{path}[{index}]"));
                }
            }
        }
        _ => {
            return format!("{path} ({before:?} -> {after:?})");
        }
    }
    format!("{path} (different serialized ordering)")
}
