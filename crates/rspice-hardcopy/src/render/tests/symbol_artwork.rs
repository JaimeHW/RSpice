//! A placed part's artwork prints as the canvas draws it, in micrometres: a
//! source's circle round, and a turned part's level strokes level.

use super::schematic_labels::{compile, sheet};
use super::*;
use rspice_design::schematic::{component_type::ComponentType, rotation::Rotation};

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
