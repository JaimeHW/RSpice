//! A placed part's artwork prints as the canvas draws it, in micrometres: a
//! source's circle round, a turned part's level strokes level, and its
//! letters level where the canvas sets them.

use super::schematic_labels::{compile, sheet};
use super::*;
use rspice_design::schematic::{
    component_type::ComponentType,
    functional_catalog::{functional_library_binding, functional_part},
    rotation::Rotation,
};

/// The polylines the page draws within `reach` micrometres of `at`.
fn polylines_near(
    primitives: &[ScenePrimitive],
    at: (i64, i64),
    reach: i64,
) -> Vec<Vec<(i64, i64)>> {
    primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Polyline { points, .. } => Some(
                points
                    .iter()
                    .map(|point| (point.x.micrometres() as i64, point.y.micrometres() as i64))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .filter(|points| {
            points
                .iter()
                .all(|(x, y)| (x - at.0).abs() <= reach && (y - at.1).abs() <= reach)
        })
        .collect()
}

#[test]
fn a_sources_circle_prints_round_and_a_turned_grounds_bars_print_level() {
    let source = Component::new(1, ComponentType::VoltageSource, SchematicPoint::new(0, 0))
        .with_name_value("V1", "1");
    let ground = Component::new(2, ComponentType::Ground, SchematicPoint::new(200, 0))
        .with_rotation(Rotation::R180);
    let compiled = compile(&sheet(vec![source, ground]));

    // The circle: the source's longest stroke, every point the same distance
    // from its centre, to a few micrometres.
    let circle = polylines_near(&compiled.primitives, compiled.at(0.0, 0.0), 10_000)
        .into_iter()
        .max_by_key(Vec::len)
        .expect("the source draws its circle");
    assert!(circle.len() >= 16, "the circle is a curve: {circle:?}");
    let count = circle.len() as f64;
    let centre = (
        circle.iter().map(|(x, _)| *x as f64).sum::<f64>() / count,
        circle.iter().map(|(_, y)| *y as f64).sum::<f64>() / count,
    );
    let radii = circle
        .iter()
        .map(|(x, y)| (*x as f64 - centre.0).hypot(*y as f64 - centre.1))
        .collect::<Vec<_>>();
    let spread = radii.iter().copied().fold(f64::MIN, f64::max)
        - radii.iter().copied().fold(f64::MAX, f64::min);
    assert!(
        spread < 25.0,
        "the circle's radius varies by {spread:.0} µm: {circle:?}"
    );

    // The ground turned upside down: each bar and its stem is level or
    // upright, as on the canvas.
    let strokes = polylines_near(&compiled.primitives, compiled.at(200.0, 0.0), 10_000);
    assert!(!strokes.is_empty(), "the ground draws its bars");
    for stroke in &strokes {
        for pair in stroke.windows(2) {
            let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
            assert!(
                x0 == x1 || y0 == y1,
                "a ground's stroke leans from {:?} to {:?}",
                pair[0],
                pair[1]
            );
        }
    }
}

#[test]
fn scoreboard_pin_names_print_along_their_leads_after_each_turn_and_mirror() {
    use crate::sources::{SemanticComponent, SemanticSymbolSource};
    use rspice_design::symbol_generation::{generate_symbol_with_roles, pin_label_anchor};
    use rspice_design_model::port::{PortDirection, PortSpec};

    let port = |name: &str, direction| PortSpec {
        name: name.to_owned(),
        direction,
    };
    let block = generate_symbol_with_roles(
        &[
            port("rx[7:0]", PortDirection::In),
            port("valid", PortDirection::In),
            port("bad", PortDirection::In),
            port("pass", PortDirection::Out),
            port("fail", PortDirection::Out),
        ],
        &[],
    );
    let symbol = SymbolDocument::from_generated(block.clone());
    for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        let turned = matches!(rotation, Rotation::R90 | Rotation::R270);
        for (h, v) in [(false, false), (true, false), (false, true)] {
            let component =
                Component::new(1, ComponentType::CellInstance, SchematicPoint::origin())
                    .with_rotation(rotation)
                    .with_mirror_h(h)
                    .with_mirror_v(v);
            let mut page = sheet(Vec::new());
            page.components.push(SemanticComponent {
                component: component.clone(),
                symbol_source: Some(SemanticSymbolSource::Generated),
                resolved_symbol: Some(symbol.clone()),
                stimulus: None,
            });
            let compiled = compile(&page);
            for pin in &block.pins {
                let at = component.transform_point(pin_label_anchor(
                    pin.offset,
                    pin.side,
                    Some(block.body_bounds()),
                ));
                let (x, y) = compiled.at(at.x.into(), at.y.into());
                let mut letters =
                    compiled
                        .primitives
                        .iter()
                        .filter_map(|primitive| match primitive {
                            ScenePrimitive::Text {
                                text,
                                origin,
                                anchor,
                                rotation,
                                ..
                            } if text == &pin.name => Some((origin, anchor, rotation)),
                            _ => None,
                        });
                let (origin, anchor, orientation) = letters.next().expect("printed pin name");
                assert!(letters.next().is_none());
                let starts = if turned {
                    assert_eq!(*orientation, SceneTextRotation::CounterClockwise90);
                    assert_eq!(origin.y.micrometres() as i64, y);
                    at.y > 0
                } else {
                    assert_eq!(*orientation, SceneTextRotation::Upright);
                    assert_eq!(origin.x.micrometres() as i64, x);
                    at.x < 0
                };
                assert_eq!(
                    *anchor,
                    if starts {
                        TextAnchor::Start
                    } else {
                        TextAnchor::End
                    }
                );
            }
        }
    }
}

/// A functional part prints its own symbol, not a plain block, and its pins'
/// names print where the canvas letters them, level on a turned part.
#[test]
fn a_functional_part_prints_its_symbol_with_its_names_level() {
    let timer = functional_part("rspice.functional.timer555").expect("the 555 ships");
    let library = SymbolLibrary::load_embedded().expect("the artwork loads");
    let artwork = library
        .get_asset("functional_555.svg")
        .expect("the 555's artwork");
    for (rotation, mirrored) in [
        (Rotation::R0, false),
        (Rotation::R90, false),
        (Rotation::R270, true),
    ] {
        let mut page = sheet(vec![
            Component::new(1, ComponentType::CellInstance, SchematicPoint::new(0, 0))
                .with_library_cell(functional_library_binding(timer))
                .with_rotation(rotation)
                .with_mirror_h(mirrored),
        ]);
        page.components[0].resolved_symbol = None;
        page.components[0].symbol_source = None;
        let compiled = compile(&page);

        let letters = artwork.placed_letters(80.0, 100.0, rotation.degrees(), mirrored, false);
        assert_eq!(letters.len(), 8, "every pin is named");
        let printed = compiled.texts();
        for run in letters {
            let found = printed
                .iter()
                .find(|(text, ..)| *text == run.text)
                .unwrap_or_else(|| panic!("{} prints", run.text));
            let baseline = run.placed.anchor.y + 0.375 * run.size;
            let at = compiled.at(f64::from(run.placed.anchor.x), f64::from(baseline));
            assert!(
                (found.1 - at.0).abs() <= 2 && (found.2 - at.1).abs() <= 2,
                "{} {rotation:?}: prints at {found:?}, the canvas letters it at {at:?}",
                run.text
            );
        }
        let strokes = polylines_near(&compiled.primitives, compiled.at(0.0, 0.0), 50_000);
        assert_eq!(strokes.len(), artwork.paths.len(), "and its symbol's lines");
    }
}
