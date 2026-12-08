//! Spectre's `type=prbs` source, lowered to the `LFSR(...)` card RSpice
//! reads for HSPICE, so both spellings play one waveform.
//!
//! `val0` and `val1` are the levels and `period` the bit period. `rise` and
//! `fall` default to each other, and both to a tenth of the period; `delay`
//! defaults to 0. `registerlength` picks the standard maximal-length taps;
//! `lfsrtaps` lists taps as HSPICE does, and a register length given with
//! them must be their largest. `lfsrseed` lists the stages that start at
//! one, stage 1 being the input end; by default every stage does. Jitter
//! keeps its Spectre names on the card: `rjrms`, `rjseed`, `pjamp`, `pjfreq`
//! and `pjtype`.

#[cfg(test)]
mod tests;

use super::periodic::{spectre_array, unquoted};
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, error, optional_assignment,
    required_assignment, take_assignment,
};
use crate::netlist::{PRBS_MAX_LENGTH, PRBS_MIN_LENGTH, prbs_standard_taps};

pub(super) fn waveform(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    level: &dyn Fn(&str) -> String,
) -> Result<String, SpectreModelAdapterError> {
    let refuse = |message: String| {
        error(
            line,
            format!(
                "Spectre {} instance '{}' {message}",
                instance.master, instance.name
            ),
        )
    };
    let low = required_assignment(parameters, "val0", line, instance)?;
    let high = required_assignment(parameters, "val1", line, instance)?;
    let period = required_assignment(parameters, "period", line, instance)?;
    let delay = optional_assignment(parameters, "delay", "0");
    let rise = take_assignment(parameters, "rise").map(|value| value.value);
    let fall = take_assignment(parameters, "fall").map(|value| value.value);
    let tenth = format!("{{({})/10}}", expression(&period));
    let rise_time = rise
        .clone()
        .or_else(|| fall.clone())
        .unwrap_or(tenth.clone());
    let fall_time = fall.or(rise).unwrap_or(tenth);

    let mut whole_numbers = |name: &str| -> Result<Option<Vec<u32>>, SpectreModelAdapterError> {
        let Some(assignment) = take_assignment(parameters, name) else {
            return Ok(None);
        };
        spectre_array(&assignment.value)
            .iter()
            .map(|element| element.parse::<u32>().ok())
            .collect::<Option<Vec<_>>>()
            .map(Some)
            .ok_or_else(|| {
                refuse(format!(
                    "writes {name}={}; it must be written as whole numbers, not an expression",
                    assignment.written
                ))
            })
    };
    let length = whole_numbers("registerlength")?;
    let taps = whole_numbers("lfsrtaps")?;
    let seed = whole_numbers("lfsrseed")?;
    let length = match length.as_deref() {
        None => None,
        Some(&[length]) => Some(length),
        Some(_) => return Err(refuse("gives registerlength= more than one value".into())),
    };
    let taps = match (taps, length) {
        (Some(taps), None) => taps,
        (Some(taps), Some(length)) => {
            let largest = taps.iter().copied().max().unwrap_or(0);
            if largest != length {
                return Err(refuse(format!(
                    "has registerlength={length} but lfsrtaps whose largest tap is \
                     {largest}; the largest tap is the register length"
                )));
            }
            taps
        }
        (None, Some(length)) => {
            prbs_standard_taps(length)
                .map(<[u32]>::to_vec)
                .ok_or_else(|| {
                    refuse(format!(
                        "has registerlength={length}; a register has {PRBS_MIN_LENGTH} to \
                 {PRBS_MAX_LENGTH} stages"
                    ))
                })?
        }
        (None, None) => {
            return Err(refuse(
                "needs registerlength= or lfsrtaps= for its type=prbs register".into(),
            ));
        }
    };
    let length = taps.iter().copied().max().unwrap_or(0);
    if !(PRBS_MIN_LENGTH..=PRBS_MAX_LENGTH).contains(&length) {
        return Err(refuse(format!(
            "has lfsrtaps whose largest tap is {length}; a register has {PRBS_MIN_LENGTH} to \
             {PRBS_MAX_LENGTH} stages"
        )));
    }
    let seed = match seed {
        // Every stage starts at one.
        None => (1u64 << length) - 1,
        Some(stages) => {
            let mut seed = 0u64;
            for stage in stages {
                if !(1..=length).contains(&stage) {
                    return Err(refuse(format!(
                        "lists stage {stage} in lfsrseed, but its register has stages 1 to \
                         {length}"
                    )));
                }
                seed |= 1u64 << (length - stage);
            }
            seed
        }
    };
    let taps = taps
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let mut card = format!(
        "LFSR({} {} {delay} {rise_time} {fall_time} {{1/({})}} {seed} [{taps}]",
        level(&low),
        level(&high),
        expression(&period),
    );
    for name in ["rjrms", "rjseed", "pjamp", "pjfreq"] {
        if let Some(assignment) = take_assignment(parameters, name) {
            card.push_str(&format!(
                " {}={}",
                name.to_ascii_uppercase(),
                assignment.value
            ));
        }
    }
    if let Some(shape) = take_assignment(parameters, "pjtype") {
        card.push_str(&format!(" PJTYPE={}", unquoted(&shape.value)));
    }
    card.push(')');
    Ok(card)
}

/// A card value as an expression's operand: a braced expression without
/// its braces, anything else as it is.
fn expression(value: &str) -> &str {
    value
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .unwrap_or(value)
}
