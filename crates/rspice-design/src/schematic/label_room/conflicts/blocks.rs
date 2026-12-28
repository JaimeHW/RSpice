//! A generated rectangular block has a known interior. Hand-drawn and
//! imported artwork can intentionally put lettering and leads elsewhere.
use super::*;
use crate::symbol::SymbolShape;
use rspice_design_model::symbol_pin::SymbolPinSide;

impl<'s, S> SheetInk<'_, S>
where
    S: Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
{
    pub(super) fn check_blocks(
        &self,
        generated: impl Fn(&Component) -> bool,
        findings: &mut Vec<LayoutConflict>,
    ) -> FastMap<u64, LayoutRect> {
        let mut bodies = FastMap::default();
        for object in &self.objects {
            let Drawn::Part(part) = object.drawn else {
                continue;
            };
            if !generated(part)
                || part.source_symbol().is_some()
                || part.builtin_artwork().is_some()
            {
                continue;
            }
            let Some(symbol) = (self.symbol)(part) else {
                continue;
            };
            let [SymbolShape::Rectangle { min, max, .. }] = symbol.document().body.as_slice()
            else {
                continue;
            };
            let world = |p| part.pos + part.transform_point(symbol.effective_point(p));
            let Some(body) = ink::bounds([*min, *max].map(|p| {
                let p = world(p);
                LayoutPoint::new(p.x as f32, p.y as f32)
            })) else {
                continue;
            };
            let mut report = |code, message, fix| {
                findings.push(LayoutConflict {
                    id: part.id,
                    name: part.name.clone(),
                    at: part.pos,
                    code,
                    message,
                    fix,
                })
            };
            let items = object.ink.get_or_init(|| self.ink_of(object.drawn));
            if let Some((code, message)) = check_pins(symbol, *min, *max, body, items) {
                report(
                    code,
                    message,
                    "Open the generated symbol and preview Auto-layout symbol.",
                );
            }
            // Test the drawn strokes, not the enclosing box of a bent route.
            let interior = grown(body, -1.0);
            let mut crossed = false;
            let mut crowded = false;
            for index in self.near(body) {
                let Some(other) = self.objects.get(index as usize) else {
                    continue;
                };
                if !ink::overlaps(other.reach, body) {
                    continue;
                }
                match other.drawn {
                    Drawn::Wire(_) | Drawn::Bus(_) | Drawn::Tap(_) if !crossed => {
                        crossed = other
                            .ink
                            .get_or_init(|| self.ink_of(other.drawn))
                            .iter()
                            .any(|&item| !matches!(item, Ink::Letters(_)) && item.meets(interior));
                    }
                    // Each pair is checked once, against blocks already seen.
                    Drawn::Part(_) if !crowded => {
                        crowded = bodies
                            .get(&other.id)
                            .is_some_and(|&area| ink::overlaps(area, body));
                    }
                    _ => {}
                }
            }
            if crossed {
                report(
                    "LAYOUT-ROUTE-BODY",
                    "Wire or bus crosses a block",
                    "Route around the block and end the wire at its pin.",
                );
            }
            if crowded {
                report(
                    "LAYOUT-BLOCK-BLOCK",
                    "Block bodies overlap",
                    "Move the blocks apart to leave room for their pins.",
                );
            }
            bodies.insert(part.id, body);
        }
        bodies
    }
}

fn check_pins(
    symbol: &ResolvedCellSymbol,
    min: Point,
    max: Point,
    body: LayoutRect,
    items: &[Ink],
) -> Option<(&'static str, &'static str)> {
    let mut named = 0;
    for pin in symbol.connectable_pins() {
        let p = symbol.pin_lead_inner(pin) + symbol.document().origin;
        let on_edge = match pin.side {
            SymbolPinSide::Left => p.x == min.x && min.y < p.y && p.y < max.y,
            SymbolPinSide::Right => p.x == max.x && min.y < p.y && p.y < max.y,
            SymbolPinSide::Top => p.y == min.y && min.x < p.x && p.x < max.x,
            SymbolPinSide::Bottom => p.y == max.y && min.x < p.x && p.x < max.x,
        };
        if !on_edge {
            return Some((
                "LAYOUT-PIN-EDGE",
                "Pin lead misses its edge or lands on a corner",
            ));
        }
        if !pin.name_hidden && !pin.name.is_empty() {
            named += 1;
        }
    }
    // A lone rectangle has no body lettering. Pin names precede the
    // instance name and value in the ink the label placer already measured.
    let mut boxes = items
        .iter()
        .filter_map(|item| match item {
            Ink::Letters(area) => Some(*area),
            _ => None,
        })
        .take(named)
        .collect::<Vec<_>>();
    if boxes.iter().any(|area| {
        area.min.x < body.min.x
            || area.max.x > body.max.x
            || area.min.y < body.min.y
            || area.max.y > body.max.y
    }) {
        return Some((
            "LAYOUT-PIN-BORDER",
            "Pin name extends beyond the block outline",
        ));
    }
    // Sweep along the longer dimension. Only test neighbors within a name.
    let across = body.width() > body.height();
    let axis = |point: LayoutPoint| if across { point.x } else { point.y };
    boxes.sort_unstable_by(|a, b| axis(a.min).total_cmp(&axis(b.min)));
    for (i, &a) in boxes.iter().enumerate() {
        if boxes[i + 1..]
            .iter()
            .take_while(|b| axis(b.min) < axis(a.max))
            .any(|&b| ink::overlaps(a, b))
        {
            return Some(("LAYOUT-PIN-TEXT", "Pin names overlap inside the block"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{
        component_type::ComponentType, document::SchematicDocument, rotation::Rotation, wire::Wire,
    };
    use crate::symbol::SymbolDocument;
    use rspice_design_model::port::{PortDirection, PortSpec};

    #[test]
    fn check_pin_geometry_only_for_generated_blocks_in_rendered_orientation() {
        let ports = [
            PortSpec {
                name: "rx[7:0]".into(),
                direction: PortDirection::In,
            },
            PortSpec {
                name: "valid".into(),
                direction: PortDirection::In,
            },
            PortSpec {
                name: "pass".into(),
                direction: PortDirection::Out,
            },
        ];
        let mut artwork = SymbolDocument::generated_from_ports(&ports);
        let doc = SchematicDocument {
            components: vec![
                Component::new(1, ComponentType::CellInstance, Point::new(-60, 30))
                    .with_rotation(Rotation::R90)
                    .with_mirror_h(true),
            ],
            ..Default::default()
        };
        let check = |drawing: &SymbolDocument, generated| {
            let symbol = ResolvedCellSymbol::from_authored_document(drawing.clone(), &ports);
            layout_conflicts(
                LabelGround::of(&doc, &|_| false),
                |_| Some(&symbol),
                |_| generated,
            )
        };
        assert!(check(&artwork, true).is_empty());
        let p = artwork.pins[0].position.unwrap();
        artwork.pins[0].position = Some(p + Point::new(0, 200));
        assert_eq!(check(&artwork, true)[0].code, "LAYOUT-PIN-EDGE");
        assert!(check(&artwork, false).is_empty());
        artwork.pins[0].position = Some(p);
        artwork.pins[0].name_offset = Some(200);
        assert_eq!(check(&artwork, true)[0].code, "LAYOUT-PIN-BORDER");
        artwork.pins[0].name_offset = None;
        artwork.pins[0].position = artwork.pins[1].position.map(|p| p + Point::new(0, -3));
        assert_eq!(check(&artwork, true)[0].code, "LAYOUT-PIN-TEXT");
    }

    #[test]
    fn only_a_route_entering_the_block_counts_as_crossing_it() {
        let symbol = ResolvedCellSymbol::from_generated(&[PortSpec {
            name: "mosi".into(),
            direction: PortDirection::Out,
        }]);
        let mut doc = SchematicDocument {
            components: vec![Component::new(
                1,
                ComponentType::CellInstance,
                Point::origin(),
            )],
            wires: vec![Wire::new(
                2,
                vec![
                    Point::new(-150, 0),
                    Point::new(-150, 120),
                    Point::new(150, 120),
                    Point::new(150, 0),
                ],
            )],
            ..Default::default()
        };
        let check = |doc: &SchematicDocument| {
            layout_conflicts(
                LabelGround::of(doc, &|_| false),
                |_| Some(&symbol),
                |_| true,
            )
        };
        assert!(check(&doc).is_empty());
        doc.wires[0].points = vec![Point::new(-150, 0), Point::new(150, 0)];
        assert_eq!(check(&doc)[0].code, "LAYOUT-ROUTE-BODY");
        doc.wires.clear();
        doc.components.push(Component::new(
            3,
            ComponentType::CellInstance,
            Point::new(10, 10),
        ));
        assert_eq!(check(&doc)[0].code, "LAYOUT-BLOCK-BLOCK");
    }
}
