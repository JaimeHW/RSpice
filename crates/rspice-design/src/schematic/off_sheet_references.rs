//! Where an off-sheet connector's partners stand: the page and zone of every
//! connector of the same name on another sheet of the drawing, which the
//! canvas and the printed page both letter by the connector's flag, as
//! KiCad letters intersheet references beside a global label.
//!
//! The reference stands behind the flag, on its line. Where something is
//! drawn there it takes the first free place beside the flag instead
//! ([`placed_partner_references`]), and where none is free it is left out:
//! it never lies on a wire, a part, a name or another connector.

use std::collections::{BTreeMap, HashMap};

use rspice_design_model::Point;
use rspice_design_model::design_management::{SheetCatalog, SheetId};

use super::{
    component::Component,
    ink,
    label_layout::{
        LayoutRect, PartnerReferencePlace, partner_reference_box, partner_reference_places,
    },
    label_room::{AIR_ACROSS, SheetInk},
    label_side::LabelGround,
    net_label::NetLabel,
};
use crate::resolved_symbol::ResolvedCellSymbol;

/// One place an off-sheet connector's partners stand: a page of the drawing,
/// the zone there, and the first partner standing in it, which is where a
/// reader following the connector goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffSheetPartnerPlace {
    pub page: u32,
    /// `None` where the page's format draws no zones.
    pub zone: Option<String>,
    pub sheet: SheetId,
    /// The partner connector.
    pub connector: u64,
    pub at: Point,
}

impl OffSheetPartnerPlace {
    /// The place as the reference letters it: `p2 B3`, or `p2` on a page
    /// without zones.
    pub fn reference(&self) -> String {
        match &self.zone {
            Some(zone) => format!("p{} {zone}", self.page),
            None => format!("p{}", self.page),
        }
    }
}

/// What one off-sheet connector letters by its flag, and where.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerReference {
    /// Where its partners stand, such as `p2 B3, p4 A1`.
    pub text: String,
    pub place: PartnerReferencePlace,
}

/// Where each connector of the sheet `ground` draws letters its reference,
/// `references` by connector: behind its flag while nothing is drawn there,
/// else at the first free place beside it. A connector with no free place
/// letters none.
///
/// Every connector whose usual place is free has it before any other takes
/// one beside its flag, so a reference that gives way takes nobody's place.
/// `symbol` gives the authored symbol a library cell instance is drawn with.
pub fn placed_partner_references<'s>(
    ground: LabelGround<'_>,
    mut references: HashMap<u64, String>,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> HashMap<u64, PartnerReference> {
    let mut waiting = (ground.labels())
        .filter_map(|label| Some((label, references.remove(&label.id)?)))
        .collect::<Vec<_>>();
    let area_at = |label: &NetLabel, text: &str, place| {
        let area = partner_reference_box(label, text, place)?;
        Some(if label.side.is_up_or_down() {
            ink::taller(area, AIR_ACROSS)
        } else {
            ink::wider(area, AIR_ACROSS)
        })
    };
    let reach = (waiting.iter())
        .flat_map(|(label, text)| {
            let places = partner_reference_places(label).into_iter();
            places.filter_map(|place| area_at(label, text, place))
        })
        .reduce(ink::joined);
    let Some(reach) = reach else {
        return HashMap::new();
    };
    let sheet = SheetInk::of(ground, symbol, reach);
    let mut taken: Vec<LayoutRect> = Vec::new();
    let mut placed = HashMap::new();
    for usual in [true, false] {
        waiting.retain_mut(|(label, text)| {
            let free = partner_reference_places(label)
                .into_iter()
                .filter(|place| (*place == PartnerReferencePlace::Behind) == usual)
                .filter_map(|place| Some((place, area_at(label, text, place)?)))
                .find(|(_, area)| {
                    sheet.is_free(*area) && !taken.iter().any(|it| ink::overlaps(*it, *area))
                });
            let Some((place, area)) = free else {
                return true;
            };
            taken.push(area);
            let text = std::mem::take(text);
            placed.insert(label.id, PartnerReference { text, place });
            false
        });
    }
    placed
}

/// What each off-sheet connector on `sheet` letters by its flag: the page
/// and zone of every connector of the same name on another sheet, such as
/// `p2 B3, p4 A1`, so a reader can find where the signal goes.
///
/// `zone_at` names the zone a point stands in on a sheet, such as `B3`, or
/// `None` where that sheet's format draws no zones; such a page gives its
/// number alone. A connector with no partner on another sheet letters
/// nothing, and neither does a drawing of one sheet. An object the catalog
/// assigns to no sheet stands on the active one, as the canvas draws it.
pub fn off_sheet_partner_references(
    net_labels: &[NetLabel],
    catalog: &SheetCatalog,
    sheet: SheetId,
    zone_at: impl FnMut(SheetId, Point) -> Option<String>,
) -> HashMap<u64, String> {
    off_sheet_partner_places(net_labels, catalog, sheet, zone_at)
        .into_iter()
        .map(|(connector, places)| (connector, partner_places_text(&places)))
        .collect()
}

/// What a connector letters for partners at `places`, such as `p2 B3, p4 A1`.
pub fn partner_places_text(places: &[OffSheetPartnerPlace]) -> String {
    let places = places.iter().map(OffSheetPartnerPlace::reference);
    places.collect::<Vec<_>>().join(", ")
}

/// The places [`off_sheet_partner_references`] letters for each off-sheet
/// connector on `sheet`, in the order it letters them: by page, then zone.
pub fn off_sheet_partner_places(
    net_labels: &[NetLabel],
    catalog: &SheetCatalog,
    sheet: SheetId,
    mut zone_at: impl FnMut(SheetId, Point) -> Option<String>,
) -> HashMap<u64, Vec<OffSheetPartnerPlace>> {
    let Some(active) = catalog.active_sheet_id() else {
        return HashMap::new();
    };
    // Two connectors are partners when the netlister would join them, and
    // it folds ASCII case.
    let mut by_name: BTreeMap<String, Vec<(SheetId, &NetLabel)>> = BTreeMap::new();
    for connector in net_labels {
        if connector.kind.off_sheet_direction().is_some() {
            let on = catalog.sheet_for_object(connector.id).unwrap_or(active);
            by_name
                .entry(connector.name.trim().to_ascii_lowercase())
                .or_default()
                .push((on, connector));
        }
    }
    let mut places = HashMap::new();
    for connectors in by_name.values() {
        let mut partners = None;
        for &(on, connector) in connectors {
            if on != sheet {
                continue;
            }
            // Every connector of a name on `sheet` has the same partners.
            let partners = partners.get_or_insert_with(|| {
                let mut partners = connectors
                    .iter()
                    .filter(|(elsewhere, _)| *elsewhere != sheet)
                    .filter_map(|&(elsewhere, partner)| {
                        let (page, _) = catalog.page_number_and_count(elsewhere)?;
                        Some(OffSheetPartnerPlace {
                            page,
                            zone: zone_at(elsewhere, partner.pos),
                            sheet: elsewhere,
                            connector: partner.id,
                            at: partner.pos,
                        })
                    })
                    .collect::<Vec<_>>();
                partners.sort_by(|a, b| {
                    (a.page, &a.zone, a.connector).cmp(&(b.page, &b.zone, b.connector))
                });
                partners.dedup_by(|later, first| {
                    (later.page, &later.zone) == (first.page, &first.zone)
                });
                partners
            });
            if !partners.is_empty() {
                places.insert(connector.id, partners.clone());
            }
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{
        document::SchematicDocument, label_layout::TextEdge, net_label::NetLabelSide, wire::Wire,
    };
    use PartnerReferencePlace::{Behind, Over, Under};
    use rspice_design_model::design_management::CrossSheetPortDirection;

    fn connector(id: u64, (x, y): (i32, i32), side: NetLabelSide) -> NetLabel {
        let direction = CrossSheetPortDirection::InOut;
        NetLabel {
            side,
            ..NetLabel::off_sheet(id, Point::new(x, y), "mid", direction)
        }
    }

    /// A place on the sheet, `(x, y)`.
    type At = (i32, i32);

    /// Where each of `labels` letters `p2 B4` with `wires` drawn as well, less
    /// the objects from 100 on, which stand on another sheet.
    fn places(
        labels: &[NetLabel],
        wires: &[(At, At)],
        first_wire: u64,
    ) -> Vec<Option<PartnerReferencePlace>> {
        let point = |(x, y): At| Point::new(x, y);
        let document = SchematicDocument {
            net_labels: labels.to_vec(),
            wires: (first_wire..)
                .zip(wires)
                .map(|(id, (from, to))| Wire::segment(id, point(*from), point(*to)))
                .collect(),
            ..Default::default()
        };
        let references = (labels.iter())
            .map(|label| (label.id, "p2 B4".to_owned()))
            .collect();
        let placed = placed_partner_references(
            LabelGround::of(&document, &|id| id >= 100),
            references,
            |_| None,
        );
        (labels.iter())
            .map(|label| Some(placed.get(&label.id)?.place))
            .collect()
    }

    /// A page reference stands behind its connector's flag until something is
    /// drawn there, then over a level flag or left of one that stands up,
    /// then under it or right of it, and nowhere where all three are taken.
    #[test]
    fn a_reference_takes_the_first_free_place_by_its_flag() {
        let centre = TextEdge::Center;
        let level = [connector(1, (0, 0), NetLabelSide::Right)];
        let (behind, over, under) = (
            ((60, -100), (60, 100)),
            ((-50, -20), (150, -20)),
            ((-50, 20), (150, 20)),
        );
        assert_eq!(places(&level, &[], 10), [Some(Behind)]);
        assert_eq!(places(&level, &[behind], 10), [Some(Over(centre))]);
        assert_eq!(places(&level, &[behind, over], 10), [Some(Under(centre))]);
        assert_eq!(places(&level, &[behind, over, under], 10), [None]);
        // What another sheet draws there is not in the way.
        assert_eq!(places(&level, &[behind, over], 100), [Some(Behind)]);

        let upright = [connector(1, (0, 0), NetLabelSide::Above)];
        let turned = |((ax, ay), (bx, by)): ((i32, i32), (i32, i32))| ((ay, -ax), (by, -bx));
        let (behind, left, right) = (turned(behind), turned(over), turned(under));
        assert_eq!(places(&upright, &[behind], 10), [Some(Over(centre))]);
        assert_eq!(places(&upright, &[behind, left], 10), [Some(Under(centre))]);
        assert_eq!(places(&upright, &[behind, left, right], 10), [None]);
    }

    /// Beside its flag a reference that has no room on the flag's middle
    /// stands level with one of the flag's ends.
    #[test]
    fn a_reference_moves_along_its_flag_to_a_free_place() {
        let level = [connector(1, (0, 0), NetLabelSide::Right)];
        let behind = ((60, -100), (60, 100));
        let across_the_point = ((5, -100), (5, -8));
        assert_eq!(
            places(&level, &[behind, across_the_point], 10),
            [Some(Over(TextEdge::End))]
        );
    }

    /// Of two connectors that share the room behind them the first keeps it,
    /// and one that stands in the other's room keeps its own.
    #[test]
    fn a_reference_gives_way_to_another_connector_and_its_reference() {
        let facing = [
            connector(1, (0, 0), NetLabelSide::Right),
            connector(2, (120, 0), NetLabelSide::Left),
        ];
        assert_eq!(
            places(&facing, &[], 10),
            [Some(Behind), Some(Over(TextEdge::Center))]
        );
        let across = [
            connector(1, (0, 0), NetLabelSide::Right),
            connector(2, (70, 0), NetLabelSide::Above),
        ];
        assert_eq!(
            places(&across, &[((70, 0), (180, 0))], 10),
            [Some(Over(TextEdge::Center)), Some(Behind)]
        );
    }
}
