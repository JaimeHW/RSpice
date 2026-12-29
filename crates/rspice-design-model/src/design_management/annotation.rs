//! What Renumber parts gives each part it numbers.

use super::*;

/// The order Renumber gives numbers in across a sheet. Either way each
/// drawing is numbered on its own and, within one, sheet by sheet in page
/// order; a sheet with zones is read by its zone rows or columns, so parts
/// the eye reads as one row are numbered as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RenumberOrder {
    /// Row by row from the top, each row left to right.
    AcrossThenDown,
    /// Column by column from the left, each column top to bottom.
    DownThenAcross,
}

/// The parts a renumbering reaches among those its request lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RenumberScope {
    /// Every part the request lists.
    All,
    /// Only the parts on one sheet.
    Sheet { sheet_id: SheetId },
}

/// Where a part lies, as Renumber orders it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationPosition {
    /// The part's sheet among its cell view's sheets in page order, from 0.
    pub page: u32,
    /// The zone of the sheet's frame the origin lies in, as its row counted
    /// from the top and its column counted from the left, from 0; `None` on
    /// a sheet without zones, where each height is a row of its own.
    pub zone: Option<(u32, u32)>,
    pub x: i64,
    pub y: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationObject {
    pub object: SchematicObjectKey,
    pub current_reference: String,
    /// The letters its new name starts with, in capitals.
    pub prefix: String,
    pub sheet_id: Option<SheetId>,
    pub position: AnnotationPosition,
    /// The part keeps its name, and no other part of its drawing is given it.
    pub keep: bool,
}

/// What Renumber is asked to number. Each drawing is numbered on its own:
/// `R1` in a block and `R1` in the drawing that places it are two parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenumberRequest {
    pub scope: RenumberScope,
    pub order: RenumberOrder,
    pub objects: Vec<AnnotationObject>,
}

impl RenumberRequest {
    /// The parts in scope, in the order Renumber numbers them, kept parts
    /// among them.
    #[must_use]
    pub fn sequence(&self) -> Vec<&AnnotationObject> {
        let mut selected = self
            .objects
            .iter()
            .filter(|object| object_in_scope(object, &self.scope))
            .collect::<Vec<_>>();
        sort_annotation_objects(&mut selected, self.order);
        selected
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationMapping {
    pub old_reference: String,
    pub new_reference: String,
}

/// The new name of each part Renumber renames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenumberPreview {
    pub mappings: BTreeMap<SchematicObjectKey, AnnotationMapping>,
}

/// Work out the names Renumber gives the parts `request` lists.
pub fn preview_renumbering(
    request: &RenumberRequest,
) -> Result<RenumberPreview, DesignManagementError> {
    validate_renumber_request(request)?;
    let selected = request.sequence();
    if selected.is_empty() {
        return Err(DesignManagementError::EmptyRenumberScope);
    }

    let selected_ids = selected
        .iter()
        .map(|object| object.object.clone())
        .collect::<HashSet<_>>();
    // Each drawing's names are its own. A kept name, and the name of a
    // part out of scope, is occupied even when its owner sorts after a
    // part being numbered; otherwise the same name could be given twice.
    let name_in_drawing = |object: &AnnotationObject, reference: &str| {
        (
            object.object.cell_view_key().to_owned(),
            case_fold(reference),
        )
    };
    let mut occupied = request
        .objects
        .iter()
        .filter(|object| !selected_ids.contains(&object.object) || object.keep)
        .map(|object| name_in_drawing(object, &object.current_reference))
        .collect::<HashSet<_>>();
    let mut mappings = BTreeMap::new();
    for object in selected {
        if object.keep {
            continue;
        }
        let new_reference = allocate_reference(&object.prefix, |candidate| {
            occupied.contains(&name_in_drawing(object, candidate))
        })?;
        occupied.insert(name_in_drawing(object, &new_reference));
        // A part whose name is already the one it would get is left
        // alone, so names that run in order change nothing.
        if new_reference == object.current_reference {
            continue;
        }
        mappings.insert(
            object.object.clone(),
            AnnotationMapping {
                old_reference: object.current_reference.clone(),
                new_reference,
            },
        );
    }
    if mappings.is_empty() {
        return Err(DesignManagementError::NoChanges("reference annotation"));
    }
    Ok(RenumberPreview { mappings })
}
