//! Labels that carry the name of a supply on the same drawing without being
//! on its net.
//!
//! A supply symbol names a net of the whole design, and a label names one of
//! its own drawing, so the two are separate nets that read alike. They stay
//! apart: the design check says so once for each name, and the labels can be
//! made the supply's own symbol.

use super::{
    document::SchematicDocument,
    label_side::{LabelGround, supply_standing_at},
    net_label::{NetLabel, NetLabelDrawing, NetLabelSide, SupplyGlyph},
};
use crate::connectivity::{ExtractedConnectivity, name_key};
use std::collections::BTreeSet;

/// A name `document` writes on a label of one net and on a supply of another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NamedLikeSupply<'d> {
    /// The name as the first of the labels has it.
    pub label: &'d str,
    /// The name as the supply has it.
    pub supply: &'d str,
}

/// Each name the drawing writes on labels of one net and on a supply of
/// another, once, in the order the labels were placed.
pub(crate) fn names_apart_from_supplies<'d>(
    document: &'d SchematicDocument,
    connectivity: &ExtractedConnectivity,
) -> Vec<NamedLikeSupply<'d>> {
    let mut told = BTreeSet::new();
    let apart = |label: &&NetLabel| {
        let supply = connectivity.net_named(&format!("{}!", label.name.trim()));
        let own = connectivity.net_at(label.pos);
        matches!((supply, own), (Some(supply), Some(own)) if supply.id != own.id)
    };
    (document.net_labels.iter())
        .filter(|label| label.global_declaration().is_none())
        .filter(apart)
        .filter(|label| told.insert(name_key(label.name.trim())))
        .map(|label| NamedLikeSupply {
            label: label.name.trim(),
            supply: supply_named(document, &label.name).map_or(label.name.trim(), |(name, _)| name),
        })
        .collect()
}

/// The supply the drawing has under `name`, as it writes the name and as its
/// symbol is drawn: a supply symbol, else a label or a pin of a part that
/// names the net of the whole design.
fn supply_named<'d>(document: &'d SchematicDocument, name: &str) -> Option<(&'d str, SupplyGlyph)> {
    let bare = |name: &'d str| name.trim().trim_end_matches('!');
    let key = name_key(name.trim());
    let labels = (document.net_labels.iter())
        .filter(|label| label.global_declaration().is_some() && name_key(bare(&label.name)) == key);
    let symbol = labels.clone().find_map(|label| {
        let glyph = label.kind.supply_glyph()?;
        Some((bare(&label.name), glyph))
    });
    symbol.or_else(|| {
        let pins = document.components.iter().flat_map(|part| part.pin_nets());
        let name = labels
            .map(|label| bare(&label.name))
            .chain(pins.map(|(_, net)| bare(net)))
            .find(|net| name_key(net) == key)?;
        Some((name, SupplyGlyph::for_name(name)))
    })
}

/// The labels of `document` that carry `name` beside a supply of that name,
/// in any letter case. None while the drawing has no such supply.
pub fn labels_named_like_supply(document: &SchematicDocument, name: &str) -> Vec<u64> {
    if supply_named(document, name).is_none() {
        return Vec::new();
    }
    let key = name_key(name.trim());
    (document.net_labels.iter())
        .filter(|label| label.global_declaration().is_none() && name_key(label.name.trim()) == key)
        .map(|label| label.id)
        .collect()
}

/// Make every label that carries `name` beside a supply of that name the
/// supply's own symbol, upright where nothing is in its way. `sheet` says
/// which sheet an object is drawn on. Returns how many there were.
pub(super) fn connect_to_supply<S: PartialEq>(
    document: &mut SchematicDocument,
    name: &str,
    sheet: impl Fn(u64) -> S,
) -> usize {
    let Some((supply, glyph)) = supply_named(document, name) else {
        return 0;
    };
    let supply = supply.to_owned();
    let stood = labels_named_like_supply(document, name)
        .into_iter()
        .filter_map(|id| {
            let label = document.net_labels.iter().find(|label| label.id == id)?;
            let own = sheet(id);
            let elsewhere = |other: u64| sheet(other) != own;
            let ground = LabelGround::of(document, &elsewhere);
            Some((id, supply_standing_at(ground, label.pos, glyph)))
        })
        .collect::<Vec<_>>();
    for (id, kind) in &stood {
        for label in document
            .net_labels
            .iter_mut()
            .filter(|label| label.id == *id)
        {
            label.kind = *kind;
            label.name.clone_from(&supply);
            label.side = NetLabelSide::Right;
            label.text_offset = None;
            label.drawing = NetLabelDrawing::Native;
        }
    }
    stood.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drc::{
        DrcConfig, DrcLocation, DrcSeverity, DrcViolation, DrcViolationType, run_live_check,
    };
    use crate::hierarchy::HierarchySource;
    use crate::library::LibraryCatalog;
    use crate::schematic::{
        component::Component,
        component_type::ComponentType,
        net_label::{NetLabelKind, SupplyDirection},
        owned::Schematic,
    };
    use rspice_design_model::{Point, cell_view::CellViewRef};
    use std::collections::HashMap;

    /// A source that drives the `+` pin of V1, and R2 and R3 beside it, each
    /// `+` pin under the label given for it.
    fn drawing(labels: [Option<NetLabel>; 3]) -> SchematicDocument {
        let mut document = SchematicDocument::default();
        let kinds = [
            (ComponentType::VoltageSource, "V1"),
            (ComponentType::Resistor, "R2"),
            (ComponentType::Resistor, "R3"),
        ];
        for ((index, (kind, name)), label) in (0..).zip(kinds).zip(labels) {
            let part = Component::new(index + 1, kind, Point::new(200 * index as i32, 0))
                .with_name_value(name, "1");
            let plus = part.terminal_positions()[0].1;
            document.net_labels.extend(label.map(|label| NetLabel {
                id: 10 + index,
                pos: plus,
                ..label
            }));
            document.components.push(part);
        }
        document
    }

    fn label(name: &str) -> Option<NetLabel> {
        Some(NetLabel::new(0, Point::origin(), name))
    }

    fn supply(name: &str) -> Option<NetLabel> {
        let glyph = SupplyGlyph::Arrow;
        Some(NetLabel::supply(0, Point::origin(), name, glyph))
    }

    fn found(document: &SchematicDocument) -> Vec<DrcViolation> {
        let (libraries, views) = (
            LibraryCatalog::default(),
            HashMap::from([("work/top/schematic".to_owned(), document.clone())]),
        );
        let checked = run_live_check(
            document,
            &CellViewRef::new("work", "top", "schematic"),
            &HierarchySource::from_workspace(&libraries, &views),
            &DrcConfig::default(),
        );
        (checked.violations().iter())
            .filter(|finding| finding.violation_type == DrcViolationType::SupplyNamedLabel)
            .cloned()
            .collect()
    }

    #[test]
    fn a_name_on_a_supply_and_on_labels_of_another_net_is_warned_about_once() {
        let apart = drawing([supply("VDD"), label("vdd"), label("VDD")]);
        let [finding] = &found(&apart)[..] else {
            panic!("one finding for the name: {:?}", found(&apart));
        };
        assert_eq!(finding.message, "Not connected to the VDD supply");
        assert_eq!(finding.severity, DrcSeverity::Warning);
        let name = "vdd".to_owned();
        assert_eq!(finding.location, DrcLocation::NetLabel { name });

        // A part whose pin joins the supply by itself has it on the drawing
        // as a supply symbol does.
        let mut by_pin = drawing([None, label("VDD"), None]);
        by_pin.components[0].set_pin_net("+", "VDD");
        assert_eq!(found(&by_pin).len(), 1);

        let mut joined = apart;
        let on_supply = joined.net_labels[0].pos;
        (joined.net_labels).push(NetLabel::new(20, on_supply, "VDD"));
        let other_name = drawing([supply("VDD"), label("VCC"), label("VDDA")]);
        let no_supply = drawing([label("VDD"), label("VDD"), None]);
        for document in [joined, other_name, no_supply] {
            assert_eq!(found(&document), []);
        }
    }

    #[test]
    fn labels_named_like_a_supply_become_its_symbol_and_join_it() {
        let apart = drawing([supply("VDD"), label("vdd"), label("VDD")]);
        let mut schematic = Schematic::from_document(apart);
        assert_eq!(schematic.connect_labels_to_supply("vdd", |_| ()), 2);

        let document = schematic.document();
        assert_eq!(found(document), []);
        for label in &document.net_labels {
            assert_eq!(label.name, "VDD");
            assert_eq!(label.global_declaration().as_deref(), Some("VDD!"));
            assert_eq!(label.kind.supply_glyph(), Some(SupplyGlyph::Arrow));
        }
        assert_eq!(
            document.net_labels[1].kind,
            NetLabelKind::Supply {
                glyph: SupplyGlyph::Arrow,
                rotation: SupplyDirection::Up.rotation_for(SupplyGlyph::Arrow),
            }
        );
        assert_eq!(schematic.connect_labels_to_supply("VDD", |_| ()), 0);
    }
}
