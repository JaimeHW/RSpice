//! Materialize authored sheets for execution.

use super::super::{document::SchematicDocument, identity::DocumentRepair};
use super::Schematic;
use rspice_design_model::{
    Point,
    design_management::{DesignManagementCatalog, DesignManagementError, SheetCatalog, SheetId},
};
use std::collections::HashMap;

impl Schematic {
    pub fn materialize_design_management_schematic(
        &self,
        design_management: &DesignManagementCatalog,
        cell_view_key: &str,
    ) -> Result<(SchematicDocument, DocumentRepair), DesignManagementError> {
        design_management.validate()?;
        let source: &SchematicDocument = &self.document;
        let mut projected = source.clone();
        let mut identity = self.identity.clone();

        if let Some(catalog) = design_management.sheet_catalog(cell_view_key) {
            let offsets = catalog
                .sheets()
                .iter()
                .enumerate()
                .map(|(index, sheet)| (sheet.id(), sheet_origin(index)))
                .collect::<HashMap<_, _>>();
            let offset_for = |object_id: u64| {
                design_management
                    .sheet_for_object_or_active(cell_view_key, object_id)
                    .and_then(|sheet_id| offsets.get(&sheet_id).copied())
                    .unwrap_or_else(Point::origin)
            };

            for component in &mut projected.components {
                component.pos = translated_point(component.pos, offset_for(component.id))?;
            }
            for wire in &mut projected.wires {
                let delta = offset_for(wire.id);
                for point in &mut wire.points {
                    *point = translated_point(*point, delta)?;
                }
            }
            for bus in &mut projected.buses {
                let delta = offset_for(bus.id);
                for point in &mut bus.points {
                    *point = translated_point(*point, delta)?;
                }
            }
            for tap in &mut projected.bus_taps {
                let delta = offset_for(tap.id);
                tap.bus_point = translated_point(tap.bus_point, delta)?;
                tap.connection_point = translated_point(tap.connection_point, delta)?;
            }
            for junction in &mut projected.junctions {
                junction.pos = translated_point(junction.pos, offset_for(junction.id))?;
            }
            for label in &mut projected.net_labels {
                label.pos = translated_point(label.pos, offset_for(label.id))?;
            }
            for note in &mut projected.design_notes {
                note.pos = translated_point(note.pos, offset_for(note.id))?;
            }
            for probe in &mut projected.probes {
                probe.position = translated_point(probe.position, offset_for(probe.id))?;
            }
            for shape in &mut projected.documentation_shapes {
                let delta = offset_for(shape.id);
                let (minimum, maximum) = shape.bounds();
                let _ = translated_point(minimum, delta)?;
                let _ = translated_point(maximum, delta)?;
                shape.translate(delta);
            }
        }

        let repaired = identity.repair_document(&mut projected);
        Ok((projected, repaired))
    }
}

/// How far apart the projection lays consecutive sheets along x.
const SHEET_STRIDE: i32 = 1_000_000;

/// Where the projection places the sheet at `ordinal`, its place in the
/// catalog. Pages are laid side by side a fixed stride apart, so coordinates
/// two pages share in the drawing never meet in the projected document.
fn sheet_origin(ordinal: usize) -> Point {
    let ordinal = i32::try_from(ordinal).unwrap_or(i32::MAX);
    Point::new(ordinal.saturating_mul(SHEET_STRIDE), 0)
}

/// The sheet a point read off the projected document lies on, and where that
/// sheet draws it, or `None` where it lies on no sheet the catalog has.
///
/// A finding located at a bare point — the missing-ground anchor, a bus
/// diagnostic — names no object whose sheet could be asked, so the sheet is
/// read off the coordinate: each sheet is laid a whole stride along, and no
/// drawing reaches half a stride from its own origin.
pub fn projected_point_sheet(catalog: &SheetCatalog, projected: Point) -> Option<(SheetId, Point)> {
    let stride = i64::from(SHEET_STRIDE);
    let ordinal = usize::try_from((i64::from(projected.x) + stride / 2).div_euclid(stride)).ok()?;
    let sheet = catalog.sheets().get(ordinal)?;
    let origin = sheet_origin(ordinal);
    Some((
        sheet.id(),
        Point::new(
            projected.x.saturating_sub(origin.x),
            projected.y.saturating_sub(origin.y),
        ),
    ))
}

/// How far the projection moved one object from where its sheet draws it.
///
/// A coordinate read off the projected document — a terminal a check located,
/// say — is on the canvas once this is taken back off it. An object no sheet
/// claims belongs to the active sheet, as it does when the projection is made.
pub fn projected_sheet_offset(catalog: &SheetCatalog, object_id: u64) -> Point {
    catalog
        .sheet_for_object(object_id)
        .or(catalog.active_sheet_id())
        .or_else(|| catalog.sheets().first().map(|sheet| sheet.id()))
        .and_then(|id| catalog.sheets().iter().position(|sheet| sheet.id() == id))
        .map_or_else(Point::origin, sheet_origin)
}

fn translated_point(point: Point, delta: Point) -> Result<Point, DesignManagementError> {
    Ok(Point::new(
        point
            .x
            .checked_add(delta.x)
            .ok_or(DesignManagementError::NumericRange(
                "materialized sheet x coordinate",
            ))?,
        point
            .y
            .checked_add(delta.y)
            .ok_or(DesignManagementError::NumericRange(
                "materialized sheet y coordinate",
            ))?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::design_management::SheetDefinition;

    const KEY: &str = "work/top/schematic";

    /// Both sheets draw a probe at (40, 60). The projection lays Output a
    /// stride along, and its probe goes with it, as every other object of
    /// the sheet does; a probe left where Output draws it read as standing
    /// on Input.
    #[test]
    fn a_probe_is_projected_onto_its_own_sheet() {
        use super::super::super::probe::SchematicProbe;
        let at = Point::new(40, 60);
        let probe = |id| SchematicProbe::new(id, at, format!("P{id}"), None).expect("a probe");
        let schematic = Schematic::from_document(SchematicDocument {
            probes: vec![probe(5), probe(6)],
            ..SchematicDocument::default()
        });
        let mut catalog = DesignManagementCatalog::default();
        let input = catalog
            .bootstrap_for_cell_view(KEY, "Input", [5, 6])
            .expect("first sheet");
        let sheets = catalog.sheet_catalog_mut(KEY).expect("sheet catalog");
        let output = sheets
            .create_sheet(
                SheetDefinition {
                    name: "Output".to_owned(),
                },
                Some(input),
            )
            .expect("second sheet");
        sheets
            .assign_objects(sheets.revision(), output, [6])
            .expect("the probe joins Output");

        let (projected, _) = schematic
            .materialize_design_management_schematic(&catalog, KEY)
            .expect("the design projects");

        let sheets = catalog.sheet_catalog(KEY).expect("sheet catalog");
        let read_back = |id| {
            let probe = projected
                .probes
                .iter()
                .find(|probe| probe.id == id)
                .expect("the probe is projected");
            projected_point_sheet(sheets, probe.position)
        };
        assert_eq!(read_back(5), Some((input, at)), "Input's probe");
        assert_eq!(read_back(6), Some((output, at)), "Output's probe");
    }
}
