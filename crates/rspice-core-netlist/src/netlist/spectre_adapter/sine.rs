//! Spectre's `type=sine` lowered onto `SIN(...)`, with each tone after the
//! first written as a `TONE(...)`.
//!
//! A Spectre sine has up to three sets of tones on one offset, delay and
//! damping: `ampl`, `freq`, `sinephase`; a second tone `ampl2`, `freq2`,
//! `sinephase2`; and any number more in `amplvec`, `freqvec`, `phasevec`.
//! Every phase is in degrees, as `SIN` and `TONE` write it. The damping is
//! the whole source's, as it is for `SIN` and `TONE`.

use super::periodic::{counted, spectre_array};
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, card_value, error,
    optional_assignment, required_assignment, take_assignment,
};

/// One tone as the card writes it: amplitude (already a level), frequency
/// and phase.
struct Tone {
    amplitude: String,
    frequency: String,
    phase: String,
}

/// The `SIN(...)` and `TONE(...)` text of a `type=sine` source. `dc` is the
/// source's `dc=`, the offset when `sinedc=` is not given, and `level` writes
/// each level as the source's kind needs it.
pub(super) fn sine_waveform(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    level: &dyn Fn(&str) -> String,
    dc: Option<String>,
) -> Result<String, SpectreModelAdapterError> {
    let offset = take_assignment(parameters, "sinedc")
        .map(|value| value.value)
        .or(dc)
        .unwrap_or_else(|| "0".to_owned());
    let delay = optional_assignment(parameters, "delay", "0");
    let damping = optional_assignment(parameters, "damp", "0");

    let mut tones = Vec::new();
    let first_given = ["ampl", "freq", "sinephase"]
        .iter()
        .any(|name| has(parameters, name));
    let second_given = ["ampl2", "freq2", "sinephase2"]
        .iter()
        .any(|name| has(parameters, name));
    let vector_given = ["amplvec", "freqvec", "phasevec"]
        .iter()
        .any(|name| has(parameters, name));
    // The first tone is the sine itself unless only other tones are given.
    if first_given || !(second_given || vector_given) {
        tones.push(Tone {
            amplitude: required_assignment(parameters, "ampl", line, instance)?,
            frequency: required_assignment(parameters, "freq", line, instance)?,
            phase: optional_assignment(parameters, "sinephase", "0"),
        });
    }
    if second_given {
        tones.push(Tone {
            amplitude: required_assignment(parameters, "ampl2", line, instance)?,
            frequency: required_assignment(parameters, "freq2", line, instance)?,
            phase: optional_assignment(parameters, "sinephase2", "0"),
        });
    }
    if vector_given {
        tones.extend(vector_tones(instance, parameters, line)?);
    }

    let mut tones = tones.into_iter();
    let first = tones.next().ok_or_else(|| {
        error(
            line,
            format!(
                "Spectre {} instance '{}' lists no tone in freqvec=; give it at least one \
                 frequency",
                instance.master, instance.name
            ),
        )
    })?;
    let mut card = format!(
        "SIN({} {} {} {delay} {damping} {})",
        level(&offset),
        level(&first.amplitude),
        first.frequency,
        first.phase
    );
    for tone in tones {
        card.push_str(&format!(
            " TONE({} {} {})",
            level(&tone.amplitude),
            tone.frequency,
            tone.phase
        ));
    }
    Ok(card)
}

/// Whether `parameters` still holds `name`.
fn has(parameters: &[SpectreModelAssignment], name: &str) -> bool {
    parameters
        .iter()
        .any(|assignment| assignment.name.eq_ignore_ascii_case(name))
}

/// The tones `freqvec=`, `amplvec=` and `phasevec=` list, paired by position.
/// The frequencies and amplitudes are required together; the phases default
/// to zero.
fn vector_tones(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<Vec<Tone>, SpectreModelAdapterError> {
    let list = |value: String| -> Vec<String> {
        spectre_array(&value)
            .iter()
            .map(|element| card_value(element).into_owned())
            .collect()
    };
    let frequencies = list(required_assignment(parameters, "freqvec", line, instance)?);
    let amplitudes = list(required_assignment(parameters, "amplvec", line, instance)?);
    let phases = take_assignment(parameters, "phasevec").map(|phases| list(phases.value));
    if amplitudes.len() != frequencies.len() {
        return Err(error(
            line,
            format!(
                "Spectre {} instance '{}' lists {} in freqvec= and {} in amplvec=; they pair by \
                 position, so give as many of each",
                instance.master,
                instance.name,
                counted(frequencies.len(), "frequency", "frequencies"),
                counted(amplitudes.len(), "amplitude", "amplitudes")
            ),
        ));
    }
    if let Some(phases) = &phases
        && phases.len() != frequencies.len()
    {
        return Err(error(
            line,
            format!(
                "Spectre {} instance '{}' lists {} in freqvec= and {} in phasevec=; they pair by \
                 position, so give as many of each",
                instance.master,
                instance.name,
                counted(frequencies.len(), "frequency", "frequencies"),
                counted(phases.len(), "phase", "phases")
            ),
        ));
    }
    Ok(frequencies
        .into_iter()
        .zip(amplitudes)
        .enumerate()
        .map(|(index, (frequency, amplitude))| Tone {
            amplitude,
            frequency,
            phase: phases
                .as_ref()
                .map_or_else(|| "0".to_owned(), |phases| phases[index].clone()),
        })
        .collect())
}

#[cfg(test)]
mod tests;
