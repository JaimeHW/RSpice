//! Renumber parts: new names in drawing order, each drawing numbered on its
//! own, published with every reference that names a renamed part as one
//! undo step.

use rspice_schematic_editor::view::drawing_sheet::{
    DRAWING_SHEET_ORIGIN, DRAWING_SHEET_WORLD_UNIT_UM, DrawingSheetGeometry,
};

use super::component_rename::RenameJournal;
use super::reference_preparation::{reference_from_key, validate_reference_document};
use super::*;
use crate::state::{
    AnnotationObject, AnnotationPosition, DrawingSheetInheritance, DrawingSheetZoneLayout,
    RenumberOrder, RenumberRequest, RenumberScope, SchematicObjectKey, SheetId,
};

/// The drawings a renumbering reaches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RenumberExtent {
    /// The sheet in front.
    #[default]
    Sheet,
    /// Every sheet of the drawing in front.
    Drawing,
    /// Every drawing of the hierarchy the drawing in front belongs to.
    Hierarchy,
}

impl Model {
    /// What Renumber parts numbers over `extent` in `order`: every named
    /// part of each drawing it reaches, the parts in `keep` keeping their
    /// names. Each drawing is numbered on its own, so a block's `R1` and
    /// the `R1` of the drawing that places it are two parts.
    pub fn renumber_request(
        &self,
        extent: RenumberExtent,
        order: RenumberOrder,
        keep: &BTreeSet<SchematicObjectKey>,
    ) -> Result<RenumberRequest, String> {
        let active = self.workspace.content.active_schematic_reference().key();
        let drawings = match extent {
            RenumberExtent::Sheet | RenumberExtent::Drawing => vec![active.clone()],
            RenumberExtent::Hierarchy => self.hierarchy_drawings(),
        };
        let catalog = &self.workspace.content.design_management;
        let sources = self.schematic_reference_sources();
        let mut objects = Vec::new();
        for drawing in &drawings {
            let Some((key, source)) = sources
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(drawing))
            else {
                continue;
            };
            let sheets = sheet_layouts(catalog, key);
            for component in &source.design.document().components {
                let prefix = component.kind.spice_prefix();
                if prefix.is_empty() || component.name.trim().is_empty() {
                    continue;
                }
                let object = SchematicObjectKey::new(key, component.id)
                    .map_err(|error| error.to_string())?;
                let sheet_id = catalog.sheet_for_object_or_active(key, component.id);
                let (page, zones) = sheet_id
                    .and_then(|id| sheets.get(&id))
                    .map_or((0, None), |(page, zones)| (*page, zones.as_ref()));
                objects.push(AnnotationObject {
                    keep: keep.contains(&object),
                    object,
                    current_reference: component.name.clone(),
                    device_family: prefix.to_owned(),
                    sheet_id,
                    position: AnnotationPosition {
                        page,
                        zone: zones.map(|zones| zone_of(zones, component.pos)),
                        x: i64::from(component.pos.x),
                        y: i64::from(component.pos.y),
                    },
                });
            }
        }
        // A drawing without sheets is one sheet: the sheet in front is all
        // of it.
        let scope = match extent {
            RenumberExtent::Sheet => catalog
                .sheet_catalog(&active)
                .and_then(|sheets| sheets.active_sheet_id())
                .map_or(RenumberScope::All, |sheet_id| RenumberScope::Sheet {
                    sheet_id,
                }),
            RenumberExtent::Drawing | RenumberExtent::Hierarchy => RenumberScope::All,
        };
        Ok(RenumberRequest {
            scope,
            order,
            objects,
        })
    }

    /// Give the parts `request` numbers their new names, with every
    /// reference that names one, as one undo step. Returns how many parts
    /// were renamed.
    pub fn renumber_parts(&mut self, request: &RenumberRequest) -> Result<usize, String> {
        let active = self.workspace.content.active_schematic_reference();
        if !self.project_open.is_open() || document_read_only(self, &active) {
            return Err(
                "Parts can be renumbered only in an open project's editable drawing.".to_owned(),
            );
        }
        let preview = self
            .workspace
            .content
            .design_management
            .annotation()
            .preview_renumbering(request)
            .map_err(|error| error.to_string())?;
        let mut names = BTreeMap::<String, BTreeMap<u64, String>>::new();
        for (object, mapping) in &preview.mappings {
            names
                .entry(object.cell_view_key().to_owned())
                .or_default()
                .insert(object.object_id(), mapping.new_reference.clone());
        }
        let sources = self.schematic_reference_sources();
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        for (drawing, names) in &names {
            let (key, source) = sources
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(drawing))
                .map(|(key, source)| (key.clone(), *source))
                .ok_or_else(|| format!("The drawing {drawing} is no longer open."))?;
            validate_reference_document(self, &key, source)?;
            // The names the list was worked out from must still be the
            // names the parts have.
            let current = &source.design.document().components;
            let changed = preview.mappings.iter().any(|(object, mapping)| {
                object.cell_view_key().eq_ignore_ascii_case(drawing)
                    && !current.iter().any(|component| {
                        component.id == object.object_id()
                            && component.name == mapping.old_reference
                    })
            });
            if changed {
                return Err(
                    "The parts changed after the new names were worked out. Renumber again."
                        .to_owned(),
                );
            }
            before.insert(key.clone(), source.clone_editor());
            after.insert(key.clone(), source.renamed_reference_candidate(names)?);
        }
        drop(sources);
        // The step is named for the drawing in front when it renamed a part
        // there, and for the first drawing it renamed one in otherwise.
        let document = before
            .keys()
            .find(|key| key.eq_ignore_ascii_case(&active.key()))
            .or_else(|| before.keys().next())
            .map(|key| reference_from_key(key))
            .transpose()?
            .unwrap_or(active);
        self.publish_component_renames(
            document,
            before,
            after,
            RenameJournal::Renumbering {
                preview: &preview,
                request,
            },
            "renumbering",
        )?;
        Ok(preview.mappings.len())
    }

    /// The drawings of the hierarchy the drawing in front belongs to: the
    /// design's, when the drawing is one of them, and otherwise the drawing
    /// and every drawing placed below it.
    fn hierarchy_drawings(&self) -> Vec<String> {
        let active = self.workspace.content.active_schematic_reference();
        let drawings = |resolution: crate::state::workspace::HierarchyResolution| {
            resolution
                .bindings
                .iter()
                .map(|binding| binding.reference.key())
                .collect::<BTreeSet<_>>()
        };
        let design = drawings(self.workspace.resolve_hierarchy_with_active(
            &self.library_manager,
            &active,
            &self.schematic,
        ));
        let mut keys = if design
            .iter()
            .any(|key| key.eq_ignore_ascii_case(&active.key()))
        {
            design
        } else {
            self.workspace
                .resolve_hierarchy_below(&self.library_manager, &active, &self.schematic)
                .map(drawings)
                .unwrap_or_default()
        };
        keys.insert(active.key());
        keys.into_iter().collect()
    }
}

/// Each sheet of `cell_view_key` with its place in page order, from 0, and
/// the zones of the frame it prints on, if that frame has any.
fn sheet_layouts(
    design_management: &DesignManagementCatalog,
    cell_view_key: &str,
) -> BTreeMap<SheetId, (u32, Option<DrawingSheetZoneLayout>)> {
    let Some(catalog) = design_management.sheet_catalog(cell_view_key) else {
        return BTreeMap::new();
    };
    let default_format = &design_management.drawing_sheet_settings().default_format;
    catalog
        .sheets()
        .iter()
        .enumerate()
        .map(|(page, sheet)| {
            let format = match sheet.page_format().inheritance {
                DrawingSheetInheritance::ProjectDefault => default_format,
                DrawingSheetInheritance::Explicit | DrawingSheetInheritance::UserDefault => {
                    sheet.page_format()
                }
            };
            let zones = DrawingSheetGeometry::from_format(format).zones;
            (sheet.id(), (u32::try_from(page).unwrap_or(u32::MAX), zones))
        })
        .collect()
}

/// The zone `point` lies in, as its row from the top and its column from
/// the left. A point off the frame takes the nearest zone, so every part of
/// a zoned sheet is read by the same bands.
fn zone_of(zones: &DrawingSheetZoneLayout, point: crate::state::Point) -> (u32, u32) {
    let unit_um = DRAWING_SHEET_WORLD_UNIT_UM as f64;
    let x_um = ((f64::from(point.x) - DRAWING_SHEET_ORIGIN.0) * unit_um).round() as i64;
    let y_um = ((f64::from(point.y) - DRAWING_SHEET_ORIGIN.1) * unit_um).round() as i64;
    let index = |boundaries: &mut dyn Iterator<Item = i64>, at: i64| {
        u32::try_from(boundaries.filter(|boundary| at >= *boundary).count()).unwrap_or(u32::MAX)
    };
    (
        index(&mut zones.row_boundaries_um(), y_um),
        index(&mut zones.column_boundaries_um(), x_um),
    )
}
