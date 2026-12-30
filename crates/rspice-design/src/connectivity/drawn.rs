//! The nets of one drawing by itself, asked by what is drawn on it.

use super::{ExtractedConnectivity, extract, net_by_id};
use crate::fast_hash::FastMap;
use crate::hierarchy::is_global_by_spelling;
use crate::schematic::component::Component;
use crate::schematic::document::SchematicDocument;
use crate::schematic::net_label::{Junction, NetLabel};
use crate::schematic::owned::{projected_sheet_offset, with_sheets_apart};
use rspice_design_model::Point;
use rspice_design_model::design_management::SheetCatalog;

/// Which net each object of one drawing is on.
///
/// The sheets of a drawing share its coordinates, so a place alone does not
/// say what stands there. Every sheet is traced in a place of its own, as the
/// deck has it, and the nets are asked for by object rather than by point.
/// What joins two sheets is a name they both write.
///
/// A net is given by its number in this extraction, to compare with another.
#[derive(Debug, Default)]
pub struct DrawnNets {
    traced: ExtractedConnectivity,
    /// How far each object was laid from where its sheet draws it, for those
    /// that were moved.
    laid: FastMap<u64, Point>,
}

/// The nets of `document` with its `sheets`: its parts as they are placed,
/// and a name global where its own spelling says so. A supply symbol's node is
/// then apart from a local net of the same name, as it is in the deck.
///
/// A drawing the deck cannot lay out, its sheets past the end of the plane,
/// has no nets here either.
pub fn extract_drawing(document: &SchematicDocument, sheets: Option<&SheetCatalog>) -> DrawnNets {
    let Ok(apart) = with_sheets_apart(document, sheets) else {
        return DrawnNets::default();
    };
    let promote = |name: &str| is_global_by_spelling(name).then(|| name.to_owned());
    let traced = extract(&apart, |_| None, promote);
    let several = sheets.filter(|sheets| sheets.sheets().len() > 1);
    let laid = several.map_or_else(FastMap::default, |sheets| {
        let labels = document.net_labels.iter().map(|label| label.id);
        let parts = document.components.iter().map(|part| part.id);
        let dots = document.junctions.iter().map(|dot| dot.id);
        labels
            .chain(parts)
            .chain(dots)
            .map(|id| (id, projected_sheet_offset(sheets, id)))
            .filter(|(_, by)| *by != Point::origin())
            .collect()
    });
    DrawnNets { traced, laid }
}

impl DrawnNets {
    /// The net the wire is on.
    pub fn of_wire(&self, wire: u64) -> Option<usize> {
        self.traced.net_of_wire(wire).map(|net| net.id)
    }

    /// The net the label stands on.
    pub fn of_label(&self, label: &NetLabel) -> Option<usize> {
        self.at(label.id, label.pos)
    }

    /// The net the dot stands on. One in the middle of a wire is on the net of
    /// that wire, which no point of the tracing says.
    pub fn of_junction(&self, junction: &Junction) -> Option<usize> {
        self.at(junction.id, junction.pos)
    }

    /// The net an interface port names: the one its only pin stands on.
    pub fn of_port(&self, port: &Component) -> Option<usize> {
        let (_, point) = port.terminal_positions().into_iter().next()?;
        self.at(port.id, point)
    }

    /// The net the drawing knows by `name`, in any letter case.
    pub fn named(&self, name: &str) -> Option<usize> {
        self.traced.net_named(name).map(|net| net.id)
    }

    /// The wires of a net.
    pub fn wires(&self, net: usize) -> &[u64] {
        net_by_id(&self.traced.nets, net).map_or(&[], |net| net.wires.as_slice())
    }

    fn at(&self, object: u64, point: Point) -> Option<usize> {
        let laid = self.laid.get(&object).copied();
        let point = laid.map_or(point, |by| point + by);
        self.traced.net_at(point).map(|net| net.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::net_label::SupplyGlyph;
    use crate::schematic::wire::Wire;
    use rspice_design_model::design_management::SheetDefinition;

    /// The catalog of a drawing with two sheets, `second` standing on the
    /// second and everything else on the first.
    fn two_sheets(second: &[u64]) -> SheetCatalog {
        let mut sheets = SheetCatalog::default();
        let named = |name: &str| SheetDefinition {
            name: name.to_owned(),
        };
        let first = sheets.create_sheet(named("Sheet 1"), None).expect("one");
        let after = sheets
            .create_sheet(named("Sheet 2"), Some(first))
            .expect("two");
        sheets
            .assign_objects(sheets.revision(), after, second.iter().copied())
            .expect("assigned");
        sheets.set_active(first).expect("in front");
        sheets
    }

    fn drawing(wires: [Wire; 2], labels: Vec<NetLabel>) -> SchematicDocument {
        SchematicDocument {
            wires: wires.into(),
            net_labels: labels,
            ..SchematicDocument::default()
        }
    }

    /// A wire that ends on the other sheet's wire, or lies on it, is a net of
    /// its own: a supply's wire and an unnamed wire at the same place on two
    /// sheets are two nets, and the unnamed one has no name.
    #[test]
    fn what_two_sheets_draw_in_one_place_is_two_nets() {
        let (left, middle, right) = (
            Point::new(300, 300),
            Point::new(400, 300),
            Point::new(500, 300),
        );
        let supply = NetLabel::supply(3, left, "VDD", SupplyGlyph::Bar);
        for second in [
            Wire::segment(2, middle, Point::new(400, 400)),
            Wire::segment(2, left, right),
        ] {
            let document = drawing(
                [Wire::segment(1, left, right), second],
                vec![supply.clone()],
            );
            let together = extract_drawing(&document, None);
            assert_eq!(together.of_wire(1), together.of_wire(2), "on one sheet");

            let sheets = two_sheets(&[2]);
            let nets = extract_drawing(&document, Some(&sheets));
            let rail = nets.of_label(&supply).expect("the rail");
            assert_eq!(nets.named("VDD!"), Some(rail));
            assert_eq!(nets.wires(rail), [1]);
            let other = nets.of_wire(2).expect("the other wire");
            assert_ne!(other, rail);
            assert_eq!(nets.wires(other), [2]);
        }
    }

    /// Off-sheet connectors of one name are one net on both sheets, and each
    /// is found where its own sheet draws it.
    #[test]
    fn a_name_two_sheets_write_is_one_net() {
        let end = Point::new(80, 0);
        let labels = [(3, Point::origin()), (4, end)].map(|(id, at)| NetLabel::new(id, at, "clk"));
        let document = drawing(
            [1, 2].map(|id| Wire::segment(id, Point::origin(), end)),
            labels.to_vec(),
        );
        let sheets = two_sheets(&[2, 4]);
        let nets = extract_drawing(&document, Some(&sheets));
        let clk = nets.named("CLK").expect("the net");
        for label in &labels {
            assert_eq!(nets.of_label(label), Some(clk));
        }
        assert_eq!(nets.wires(clk), [1, 2]);
    }
}
