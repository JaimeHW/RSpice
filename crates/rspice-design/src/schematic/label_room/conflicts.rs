//! Advisory geometry checks on request. Reuse the spatial index that places
//! names. No canvas frames, topology edits or simulation passes run these.

use super::*;

mod blocks;

/// One place the reader can visit to repair the drawing.
#[derive(Debug)]
pub struct LayoutConflict {
    pub id: u64,
    pub name: String,
    pub at: Point,
    pub code: &'static str,
    pub message: &'static str,
    pub fix: &'static str,
}

/// Check only objects on the visible sheet. Imported flags can deliberately
/// sit on their wires and retain the conventions of the source drawing.
pub fn layout_conflicts<'s>(
    ground: LabelGround<'_>,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    generated: impl Fn(&Component) -> bool,
) -> Vec<LayoutConflict> {
    let all = LayoutRect {
        min: LayoutPoint::new(f32::NEG_INFINITY, f32::NEG_INFINITY),
        max: LayoutPoint::new(f32::INFINITY, f32::INFINITY),
    };
    let sheet = SheetInk::of(ground, symbol, all);
    let mut findings = Vec::new();
    let blocks = sheet.check_blocks(generated, &mut findings);
    for name in sheet.names() {
        let label = name.label;
        // A locked name can still collide. Leave it in the review list
        // while the cleanup planner respects the lock.
        let native = label.drawing.is_native() || label.kind.is_off_sheet();
        if label.kind.supply_glyph().is_some() || !native {
            continue;
        }
        for area in judged_boxes(label, label.side, 0.0) {
            if let Some((code, message)) = sheet.text_collision(label.id, area, &blocks) {
                findings.push(LayoutConflict {
                    id: label.id,
                    name: label.name.clone(),
                    at: label.pos,
                    code,
                    message,
                    fix: if label.text_offset.is_some() {
                        "Use Move text in the Inspector or unlock the name for automatic placement."
                    } else {
                        "Arrange net labels, change the label side or give the wire more space."
                    },
                });
                break;
            }
        }
    }
    for bus in ground.buses.iter().filter(|bus| !(ground.hidden)(bus.id)) {
        let Some(area) = ink::bus_title(bus) else {
            continue;
        };
        let Some(declaration) = &bus.declaration else {
            continue;
        };
        if sheet.text_collision(bus.id, area, &blocks).is_some() {
            findings.push(LayoutConflict {
                id: bus.id,
                name: declaration.to_string(),
                at: Point::new(
                    area.center().x.round() as i32,
                    area.center().y.round() as i32,
                ),
                code: "LAYOUT-BUS-TEXT",
                message: "Bus name overlaps the drawing",
                fix: "Leave space for the bus name along its longest straight segment.",
            });
        }
    }
    findings
}

impl<'s, S> SheetInk<'_, S>
where
    S: Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
{
    fn text_collision(
        &self,
        id: u64,
        area: LayoutRect,
        blocks: &FastMap<u64, LayoutRect>,
    ) -> Option<(&'static str, &'static str)> {
        self.near(area).into_iter().find_map(|index| {
            let index = index as usize;
            if let Some(object) = self.objects.get(index) {
                if object.id == id || !ink::overlaps(object.reach, area) {
                    return None;
                }
                let ink = object.ink.get_or_init(|| self.ink_of(object.drawn));
                if !ink.iter().any(|item| item.meets(area))
                    && !blocks
                        .get(&object.id)
                        .is_some_and(|&body| ink::overlaps(body, area))
                {
                    return None;
                }
                Some(match object.drawn {
                    Drawn::Wire(_) | Drawn::Junction(_) => {
                        ("LAYOUT-LABEL-WIRE", "Net label overlaps a wire or junction")
                    }
                    Drawn::Bus(_) | Drawn::Tap(_) => {
                        ("LAYOUT-BUS-TEXT", "Net label overlaps a bus or tap")
                    }
                    Drawn::Part(_) => ("LAYOUT-LABEL-BODY", "Net label overlaps a component"),
                    _ => ("LAYOUT-ANNOTATION", "Net label overlaps an annotation"),
                })
            } else {
                let other = &self.names[index - self.objects.len()];
                (other.label.id != id && other.ink().any(|item| item.meets(area)))
                    .then_some(("LAYOUT-LABEL-LABEL", "Net labels overlap"))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{bus::BusDeclaration, document::SchematicDocument, wire::Wire};

    #[test]
    fn a_locked_name_can_be_reviewed_but_cleanup_cannot_move_it() {
        let doc = SchematicDocument {
            net_labels: vec![NetLabel {
                text_offset: Some(Point::new(0, 10)),
                ..NetLabel::new(1, Point::origin(), "SCLK")
            }],
            wires: vec![Wire::segment(2, Point::origin(), Point::new(100, 0))],
            ..Default::default()
        };
        let ground = LabelGround::of(&doc, &|_| false);
        let issues = layout_conflicts(ground, |_| None, |_| false);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].fix.contains("unlock"));
        assert!(crate::schematic::label_side::arranged_label_sides(ground, |_| None).is_empty());
    }

    #[test]
    fn label_checks_follow_sheet_membership_and_route_to_the_anchor() {
        let doc = SchematicDocument {
            net_labels: vec![NetLabel::new(1, Point::origin(), "SCLK")],
            wires: vec![
                Wire::new(2, vec![Point::origin(), Point::new(120, 0)]),
                Wire::new(3, vec![Point::new(0, -10), Point::new(120, -10)]),
            ],
            buses: vec![
                Bus::segment(
                    4,
                    Point::new(0, 100),
                    Point::new(120, 100),
                    Some(BusDeclaration::parse("RX[7:0]").unwrap()),
                )
                .unwrap(),
            ],
            ..Default::default()
        };
        let findings = layout_conflicts(LabelGround::of(&doc, &|_| false), |_| None, |_| false);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "LAYOUT-LABEL-WIRE");
        assert_eq!(findings[0].at, Point::origin());
        assert!(
            layout_conflicts(LabelGround::of(&doc, &|id| id == 3), |_| None, |_| false).is_empty()
        );
    }
}
