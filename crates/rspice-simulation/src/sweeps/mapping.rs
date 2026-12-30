//! Laying solved points onto the axis their family is read against.

use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted, poll_periodically};
use rspice_core::Value;
use rspice_core::abort_signal::AbortSignal;
use rspice_results::operating_point::OperatingPointValue;

/// One trace of a family: a quantity's value at each solved point, in the
/// order of the points.
#[derive(Debug, Clone, PartialEq)]
pub struct SweptSeries {
    /// The quantity as its trace is named, `V(out)` or `I(V1)`.
    pub name: String,
    pub unit: String,
    pub values: Vec<Value>,
}

/// The axis and the traces of the points that solved.
///
/// Every point states the same quantities in the same order: a point that
/// solved another circuit than the first is refused, since a trace through
/// both would join two different quantities.
pub fn series_over_points(
    points: &[(Value, Vec<OperatingPointValue>)],
    family: &str,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<(Vec<Value>, Vec<SweptSeries>)> {
    let Some((_, first)) = points.first() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut named = std::collections::HashSet::with_capacity(first.len());
    if first.iter().any(|quantity| {
        quantity.name.trim().is_empty() || !named.insert(quantity.name.to_ascii_lowercase())
    }) {
        return Err(ServiceRunError::Failure(format!(
            "{family} sweep reference point has an unnamed or repeated quantity"
        )));
    }
    let mut axis = Vec::with_capacity(points.len());
    let mut series = first
        .iter()
        .map(|quantity| SweptSeries {
            name: quantity.name.clone(),
            unit: quantity.unit.clone(),
            values: Vec::with_capacity(points.len()),
        })
        .collect::<Vec<_>>();
    for (index, (value, point)) in points.iter().enumerate() {
        poll_periodically(abort, index)?;
        if !value.is_finite() {
            return Err(ServiceRunError::Failure(format!(
                "{family} sweep point {} has no finite place on its axis",
                index + 1
            )));
        }
        if point.len() != series.len()
            || point
                .iter()
                .zip(&series)
                .any(|(quantity, trace)| !quantity.name.eq_ignore_ascii_case(&trace.name))
        {
            return Err(ServiceRunError::Failure(format!(
                "{family} sweep point {} changed the solved node basis",
                index + 1
            )));
        }
        axis.push(*value);
        for (quantity, trace) in point.iter().zip(&mut series) {
            if !quantity.value.is_finite() {
                return Err(ServiceRunError::Failure(format!(
                    "{family} sweep point {} returned a non-finite value for {}",
                    index + 1,
                    quantity.name
                )));
            }
            trace.values.push(quantity.value);
        }
    }
    ensure_not_aborted(abort)?;
    Ok((axis, series))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core::abort_signal::NoAbort;

    fn point(quantities: &[(&str, &str, Value)]) -> Vec<OperatingPointValue> {
        quantities
            .iter()
            .map(|(name, unit, value)| OperatingPointValue {
                name: (*name).to_owned(),
                value: *value,
                unit: (*unit).to_owned(),
            })
            .collect()
    }

    #[test]
    fn each_quantity_keeps_its_own_unit_over_the_points() {
        let points = [
            (1.0, point(&[("V(OUT)", "V", 0.5), ("I(V1)", "A", -1e-3)])),
            (2.0, point(&[("V(OUT)", "V", 0.4), ("I(V1)", "A", -2e-3)])),
        ];
        let (axis, series) =
            series_over_points(&points, "parametric", &NoAbort).expect("both points solved");
        assert_eq!(axis, [1.0, 2.0]);
        assert_eq!(
            series,
            [
                SweptSeries {
                    name: "V(OUT)".into(),
                    unit: "V".into(),
                    values: vec![0.5, 0.4],
                },
                SweptSeries {
                    name: "I(V1)".into(),
                    unit: "A".into(),
                    values: vec![-1e-3, -2e-3],
                },
            ]
        );
    }

    #[test]
    fn a_point_with_other_or_missing_quantities_is_refused() {
        let first = (25.0, point(&[("V(OUT)", "V", 1.0)]));
        for other in [
            point(&[]),
            point(&[("V(OTHER)", "V", 1.0)]),
            point(&[("V(OUT)", "V", 1.0), ("V(MORE)", "V", 1.0)]),
        ] {
            let error =
                series_over_points(&[first.clone(), (125.0, other)], "temperature", &NoAbort)
                    .expect_err("a trace never joins two different quantities");
            assert!(
                error
                    .to_string()
                    .contains("temperature sweep point 2 changed the solved node basis"),
                "{error}"
            );
        }
    }
}
