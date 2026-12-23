//! `E`, `G` and `B` sources given by a transfer that reads parameters with no
//! value where the card is read: a subcircuit's own, which every instance sets
//! for itself, or one the deck declares later. The card is kept as it was
//! written and realized once the scope it belongs to is known.

use std::cell::Cell;

use super::*;

/// The elements `element`, a deferred transfer source, stands for.
///
/// `input` and `multiplicity` are the card's own as its scope resolves them,
/// and `value` gives the rest of the card's values there.
pub(in crate::netlist) fn realize_deferred_transfer(
    element: &Element,
    input: &str,
    multiplicity: &SourceMultiplicity,
    value: &dyn Fn(&ParametricValue) -> Result<Value, ParseWithAbortError>,
) -> Result<Vec<Element>, ParseWithAbortError> {
    let ElementKind::DeferredTransfer {
        source_line,
        transfer,
        voltage_output,
        ..
    } = &element.kind
    else {
        unreachable!("only a deferred transfer source is realized here");
    };
    let name = element.name.as_str();
    let [node_pos, node_neg] = element.nodes.as_slice() else {
        return Err(ParseError::Syntax {
            line: *source_line,
            message: format!(
                "{} source '{name}' requires exactly two output nodes",
                transfer.label()
            ),
        }
        .into());
    };
    let mut realized = match transfer {
        TransferSpec::Expression { tc1, tc2, jacobian } => {
            let (expression, tc1, tc2) = (input.to_owned(), value(tc1)?, value(tc2)?);
            let (multiplicity, jacobian) = (multiplicity.clone(), *jacobian);
            let kind = if *voltage_output {
                ElementKind::BehavioralVoltage {
                    expression,
                    tc1,
                    tc2,
                    multiplicity,
                    jacobian,
                }
            } else {
                ElementKind::BehavioralCurrent {
                    expression,
                    tc1,
                    tc2,
                    multiplicity,
                    jacobian,
                }
            };
            return Ok(vec![Element {
                kind,
                ..element.clone()
            }]);
        }
        TransferSpec::Laplace { expression } => {
            let aborted = Cell::new(false);
            let parameter = |text: &str| match value(&ParametricValue::Expression(text.to_string()))
            {
                Ok(value) => Some(value),
                Err(error) => {
                    aborted.set(aborted.get() || matches!(error, ParseWithAbortError::Aborted));
                    None
                }
            };
            let realized = synthesize_laplace(
                &parameter,
                name,
                node_pos,
                node_neg,
                input,
                expression,
                *voltage_output,
                *source_line,
            );
            if aborted.get() {
                return Err(ParseWithAbortError::Aborted);
            }
            realized?
        }
        TransferSpec::Chebyshev {
            filter_kind,
            frequencies_hz,
            ripple_db,
            stop_db,
        } => synthesize_chebyshev(
            name,
            node_pos,
            node_neg,
            input,
            &ChebyshevSpec {
                kind: *filter_kind,
                frequencies_hz: frequencies_hz
                    .iter()
                    .map(value)
                    .collect::<Result<Vec<_>, _>>()?,
                ripple_db: value(ripple_db)?,
                stop_db: value(stop_db)?,
            },
            *voltage_output,
            *source_line,
        )?,
        TransferSpec::Frequency {
            table,
            units,
            delay,
        } => synthesize_freq(
            name,
            node_pos,
            node_neg,
            input,
            &table.iter().map(value).collect::<Result<Vec<_>, _>>()?,
            *units,
            value(delay)?,
            *voltage_output,
            *source_line,
        )?,
    };
    set_owner_multiplicity(&mut realized, name, multiplicity);
    Ok(realized)
}

/// Give the output source of a realization, the element named as its card
/// is, the card's multiplicity.
pub(super) fn set_owner_multiplicity(
    realized: &mut [Element],
    owner: &str,
    multiplicity: &SourceMultiplicity,
) {
    for element in realized {
        if element.name.eq_ignore_ascii_case(owner)
            && let ElementKind::BehavioralVoltage {
                multiplicity: target,
                ..
            }
            | ElementKind::BehavioralCurrent {
                multiplicity: target,
                ..
            } = &mut element.kind
        {
            *target = multiplicity.clone();
        }
    }
}
