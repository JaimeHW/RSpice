//! What an imported drawing held that did not come across.
//!
//! An import of another program's schematic brings most of it across and
//! says what it could not: a symbol with no part, a card nothing runs, a
//! file it could not read. Each such thing is a row of the Problems page,
//! filed under the drawing the import made, so a partial import does not
//! read as a complete one, as KiCad's and Altium's importers end on a report
//! of what they skipped.

use std::sync::Arc;

use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::label_position::LabelPosition;

use super::diagnostic_store::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, digest_of, mint_canonical,
};
use crate::diagnostics::LogAnchor;
use crate::product::ContentDigest;
use crate::state::{CellViewRef, Point, Rotation};
use crate::workbench::app_state::model::{Model, SlotFacts};

/// Producer identity every import record carries.
const IMPORT_PRODUCER: &str = "rspice.design.foreign-import";

/// The rule code of a part of the source file that did not come across.
const LEFT_OUT: &str = "IMPORT-LEFT-OUT";

/// A part of the source file that did not come across, and where its row
/// leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRefusal {
    pub message: String,
    /// Where it stands in the drawing: the part it names, or the note
    /// marking where a part was left out; the drawing's centre for a card
    /// or a file, which stand nowhere.
    pub at: Point,
    /// The part or the note itself. Its row stands while the drawing holds
    /// it as the import left it; one that names neither stands until it is
    /// dismissed.
    pub object: Option<u64>,
    /// The part selected on arrival, where it names a part that is drawn.
    pub component: Option<u64>,
}

impl Model {
    /// Publish what the import of `source` into `drawing` could not bring
    /// across, one row each, replacing what an earlier import into that
    /// drawing published. Following a row opens the drawing where the
    /// refusal stands, with the part it names selected, as an importer's
    /// marker in KiCad selects the item it names.
    pub fn publish_import_refusals(
        &mut self,
        drawing: &CellViewRef,
        source: &str,
        refusals: &[ImportRefusal],
        facts: SlotFacts,
    ) {
        let project = self.workspace.content.project.id();
        let revision = self.workspace.content.project.revision().get();
        let document: Arc<str> = Arc::from(drawing.key().as_str());
        let keys = refusals
            .iter()
            .map(|refusal| {
                FindingKey::new(
                    IMPORT_PRODUCER,
                    LEFT_OUT,
                    Arc::clone(&document),
                    refusal.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        let canonicals = mint_canonical(&keys, revision, "import");
        let earlier = (self.diagnostics.batches())
            .map(|batch| &batch.inputs)
            .filter(|inputs| {
                matches!(inputs, DiagnosticInputs::Import { subject, .. } if subject == drawing)
            })
            .cloned()
            .collect::<Vec<_>>();
        for inputs in &earlier {
            self.withdraw_diagnostics(inputs);
        }
        // Each is dealt with by itself, so each is filed by itself. Repeated
        // refusals are told apart by their occurrence; the drawing can still
        // fail to digest, which the log then says.
        let published = (0..).zip(refusals).zip(keys).zip(canonicals).try_for_each(
            |(((row, refusal), key), canonical)| {
                let record = DiagnosticRecord::new(
                    canonical,
                    DiagnosticLevel::Warning,
                    DiagnosticSubject::new(project, format!("Import of {source}"))
                        .in_cell_view(drawing.clone()),
                    refusal.message.clone(),
                )
                .keyed(key)
                .with_route(Some(DiagnosticRoute::Anchor(LogAnchor::Schematic {
                    cell_view: drawing.clone(),
                    x: refusal.at.x,
                    y: refusal.at.y,
                    component: refusal.component,
                    wire: None,
                    sheet: None,
                })));
                let inputs = DiagnosticInputs::Import {
                    subject: drawing.clone(),
                    row,
                    object: refusal.object,
                };
                self.publish_diagnostics(inputs, vec![record], facts)
            },
        );
        if let Err(error) = published {
            self.record(
                crate::diagnostics::LogSeverity::Warning,
                crate::diagnostics::LogSource::Studio,
                format!("What the import left out could not be listed in Problems: {error}"),
            );
        }
    }

    /// Take the row `finding` of what an import left out off the list, the
    /// reader having dealt with it or decided it needs nothing.
    pub fn dismiss_import_row(&mut self, finding: uuid::Uuid) {
        let row = self.diagnostics.batches().find(|batch| {
            matches!(batch.inputs, DiagnosticInputs::Import { .. })
                && (batch.records.iter()).any(|record| record.canonical.diagnostic_id == finding)
        });
        if let Some(inputs) = row.map(|batch| batch.inputs.clone()) {
            self.withdraw_diagnostics(&inputs);
        }
    }

    /// Where the part `component` of `drawing` stands now, where it is one an
    /// import could not bring across whole: its row outlives a move.
    pub fn imported_part_place(&self, drawing: &CellViewRef, component: u64) -> Option<Point> {
        self.diagnostics.batches().find(|batch| {
            matches!(
                &batch.inputs,
                DiagnosticInputs::Import { subject, object, .. }
                    if subject == drawing && *object == Some(component)
            )
        })?;
        let projection = self.design_projection_through_gesture().ok()?;
        let (_, schematic) = projection
            .schematic_buffers()
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&drawing.key()))?;
        let mut components = schematic.document().components.iter();
        components
            .find(|part| part.id == component)
            .map(|part| part.pos)
    }
}

/// The digest of what one row of an import is about: the part or the note
/// `object` as the drawing now holds it, wherever it stands on it, or none
/// once it is gone. A row that names neither is about the drawing alone.
pub(super) fn live_input_digest(
    model: &Model,
    subject: &CellViewRef,
    object: Option<u64>,
) -> Result<ContentDigest, String> {
    let projection = model
        .design_projection_through_gesture()
        .map_err(|error| error.to_string())?;
    let key = subject.key();
    let drawing = projection
        .schematic_buffers()
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
        .map(|(_, schematic)| schematic.document());
    let held = drawing
        .zip(object)
        .map(|(drawing, id)| object_digest(drawing, id))
        .transpose()?
        .flatten();
    digest_of(&(
        model.workspace.content.project.id(),
        subject,
        drawing.is_some(),
        held,
    ))
}

/// What the part or the note `id` of `document` is and says, whichever way
/// it is placed; `None` where the drawing holds neither.
fn object_digest(document: &SchematicDocument, id: u64) -> Result<Option<ContentDigest>, String> {
    if let Some(part) = document.components.iter().find(|part| part.id == id) {
        let mut part = part.clone();
        part.pos = Point::default();
        part.rotation = Rotation::default();
        part.mirror_h = false;
        part.mirror_v = false;
        part.name_label_pos = LabelPosition::default();
        part.value_label_pos = LabelPosition::default();
        return digest_of(&part).map(Some);
    }
    let note = document.design_notes.iter().find(|note| note.id == id);
    note.map(|note| digest_of(&(note.kind, &note.text)))
        .transpose()
}
