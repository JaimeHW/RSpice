//! Where an off-sheet connector's partners stand: the page and zone of every
//! connector of the same name on another sheet of the drawing, which the
//! canvas and the printed page both letter after the connector's tab, as
//! KiCad letters intersheet references beside a global label.

use std::collections::{BTreeMap, HashMap};

use rspice_design_model::Point;
use rspice_design_model::design_management::{SheetCatalog, SheetId};

use super::net_label::NetLabel;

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

/// What each off-sheet connector on `sheet` letters after its tab: the page
/// and zone of every connector of the same name on another sheet, such as
/// `[p2 B3, p4 A1]`, so a reader can find where the signal goes.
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
        .map(|(connector, places)| {
            let places = places
                .iter()
                .map(OffSheetPartnerPlace::reference)
                .collect::<Vec<_>>()
                .join(", ");
            (connector, format!("[{places}]"))
        })
        .collect()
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
