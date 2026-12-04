//! Spectre's periodic S-parameter analyses: `psp` around a `pss` onto
//! `.PSP`, and `hbsp` around a one-tone `hb` onto `.HBSP`.
//!
//! Both cards report the scattering between every sideband from
//! `-maxsideband` to `maxsideband` of every port, each port terminated in its
//! reference impedance at every sideband. The port and sideband pairs a
//! Spectre deck names in `portharmsvec=` or `harmsvec=` are among them. A
//! sweep relative to each port's harmonic is the offset the cards sweep; an
//! absolute one is that offset only when every port sits at harmonic zero.

use super::super::ports;
use super::{
    Carrier, describe, frequency_sweep, is_literal_zero, max_sideband, spectre_array, unquoted,
};
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, SpectreSymbols, card_value,
    error, require_no_nodes, take_assignment,
};

/// Lower `psp` to `.PSP` or `hbsp` to `.HBSP`: the S-parameters of the ports
/// it lists, in its order, at every sideband within its `maxsideband=`.
///
/// RSpice reads the S-parameters of these analyses alone, so a deck must say
/// `donoise=no`, as for a `qpsp`.
pub(in super::super) fn lower_spectre_periodic_scattering(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let master = instance.master.to_ascii_lowercase();
    require_no_nodes(instance, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    match carrier {
        Carrier::Shooting => symbols.periodic.require_driven_shooting(instance, line)?,
        Carrier::HarmonicBalance => {
            let hb = symbols
                .periodic
                .preceding_harmonic_balance(instance, line)?;
            if hb.quasi_periodic() {
                return Err(error(
                    line,
                    format!(
                        "{analysis} follows an hb of {} tones; RSpice's .HBSP reads around one \
                         tone, so give that hb one tone, or state the tones in a qpss and read \
                         the S-parameters with a qpsp",
                        hb.harmonics.len()
                    ),
                ));
            }
        }
    }
    let numbers = ports::qpsp_ports(instance, symbols, parameters, line)?;
    match take_assignment(parameters, "donoise") {
        Some(donoise) if unquoted(&donoise.value).eq_ignore_ascii_case("no") => {}
        Some(donoise) => {
            return Err(error(
                line,
                format!(
                    "{analysis} reads port noise with donoise={}; RSpice reads the S-parameters \
                     of a Spectre {master} alone, so give donoise=no",
                    donoise.written
                ),
            ));
        }
        None => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives no donoise=, and RSpice reads the S-parameters of a \
                     Spectre {master} alone, without port noise; add donoise=no"
                ),
            ));
        }
    }
    if let Some(probe) =
        take_assignment(parameters, "oprobe").or_else(|| take_assignment(parameters, "iprobe"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} names a noise probe with {}={}; RSpice reads the S-parameters of a \
                 Spectre {master} alone, so remove {}=",
                probe.name, probe.written, probe.name
            ),
        ));
    }
    if let Some(noisedata) = take_assignment(parameters, "noisedata")
        .filter(|value| !unquoted(&value.value).eq_ignore_ascii_case("no"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} writes port noise with noisedata={}; RSpice reads the S-parameters of \
                 a Spectre {master} alone, so remove noisedata=",
                noisedata.written
            ),
        ));
    }
    if let Some(mode) = take_assignment(parameters, "mode")
        .filter(|value| !unquoted(&value.value).eq_ignore_ascii_case("ss"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} gives mode={}, the mixed-mode S-parameters; RSpice reads single-ended \
                 S-parameters from a Spectre {master}, so remove mode=",
                mode.written
            ),
        ));
    }
    let relative = match take_assignment(parameters, "sweeptype") {
        None => false,
        Some(sweep) => match unquoted(&sweep.value).to_ascii_lowercase().as_str() {
            "relative" => true,
            "absolute" | "unspecified" => false,
            _ => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives sweeptype={}; RSpice reads absolute, relative or \
                         unspecified",
                        sweep.written
                    ),
                ));
            }
        },
    };
    let bound = max_sideband(instance, symbols, parameters, line, carrier)?;
    // Each pair is a port and its harmonic in `portharmsvec=`; `harmsvec=`
    // gives the harmonics alone, one per port in `ports=` order.
    let harmonics = match (
        take_assignment(parameters, "portharmsvec"),
        take_assignment(parameters, "harmsvec"),
    ) {
        (Some(_), Some(_)) => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives both portharmsvec= and harmsvec=, which each place its \
                     ports at harmonics; give one"
                ),
            ));
        }
        (Some(pairs), None) => {
            let values = spectre_array(&pairs.value);
            if !values.len().is_multiple_of(2) {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives portharmsvec={}, which is not a list of port and \
                         harmonic pairs",
                        pairs.written
                    ),
                ));
            }
            Some((
                format!("portharmsvec={}", pairs.written),
                values.into_iter().skip(1).step_by(2).collect::<Vec<_>>(),
            ))
        }
        (None, Some(listed)) => Some((
            format!("harmsvec={}", listed.written),
            spectre_array(&listed.value),
        )),
        (None, None) => None,
    };
    if let Some((written, harmonics)) = &harmonics {
        // The window must hold each named harmonic; a bound written as an
        // expression is left to the card to evaluate.
        let window = bound.trim().parse::<i64>().ok();
        let beyond = harmonics.iter().find_map(|harmonic| {
            let harmonic = harmonic.trim().parse::<i64>().ok()?;
            window
                .filter(|window| harmonic.unsigned_abs() > window.unsigned_abs())
                .map(|_| harmonic)
        });
        if let Some(harmonic) = beyond {
            return Err(error(
                line,
                format!(
                    "{analysis} places a port at harmonic {harmonic} with {written}, beyond the \
                     sidebands -{bound} to {bound} it reads; give maxsideband={} or more",
                    harmonic.unsigned_abs()
                ),
            ));
        }
    }
    if !relative {
        match &harmonics {
            Some((_, listed)) if listed.iter().all(|harmonic| is_literal_zero(harmonic)) => {}
            Some((written, _)) => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} sweeps the absolute frequency at ports it places off harmonic \
                         zero with {written}; RSpice sweeps the offset from each port's \
                         harmonic, so give sweeptype=relative"
                    ),
                ));
            }
            None => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives no portharmsvec= or harmsvec=, and Spectre's \
                         documentation does not say which harmonic it places its ports at \
                         without one, so its absolute sweep names no offset; give portharmsvec= \
                         a zero for each port, or sweeptype=relative"
                    ),
                ));
            }
        }
    }
    // The output axis only names the frequency each coefficient is plotted
    // against; the coefficients are the same.
    if let Some(axis) = take_assignment(parameters, "freqaxis").filter(|axis| {
        !["in", "out", "absin"]
            .iter()
            .any(|kind| unquoted(&axis.value).eq_ignore_ascii_case(kind))
    }) {
        return Err(error(
            line,
            format!(
                "{analysis} gives freqaxis={}; RSpice reads in, out or absin",
                axis.written
            ),
        ));
    }
    ports::take_qpsp_output_file(&analysis, parameters, line)?;
    let mut card = format!(
        "{} {sweep}",
        match carrier {
            Carrier::Shooting => ".PSP",
            Carrier::HarmonicBalance => ".HBSP",
        }
    );
    if !numbers.is_empty() {
        card.push_str(&format!(
            " PORTS=({})",
            numbers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    card.push_str(&format!(
        " MAXSIDEBAND={} FROM={}",
        card_value(&bound),
        carrier.selector()
    ));
    Ok(card)
}
