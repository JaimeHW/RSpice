//! Spectre's periodic S-parameter analyses: `psp` around a `pss` onto
//! `.PSP`, and `hbsp` around a one-tone `hb` onto `.HBSP`.
//!
//! Both cards report the scattering between every sideband from
//! `-maxsideband` to `maxsideband` of every port, each port terminated in its
//! reference impedance at every sideband. The port and sideband pairs a
//! Spectre deck names in `portharmsvec=` or `harmsvec=` are among them. A
//! sweep relative to each port's harmonic is the offset the cards sweep; an
//! absolute one is that offset only when every port sits at harmonic zero.
//!
//! Spectre's defaults, CHECKED against its 23.1 reference:
//! - psp: https://wyz569.github.io/virtuoso/doc/spectreref/chap3_re_Periodic_S-Parameter_Analysis_psp.html
//! - hbsp: https://wyz569.github.io/virtuoso/doc/spectreref/chap3_re_HB_S-Parameter_Analysis_hbsp.html
//! - qpsp: https://wyz569.github.io/virtuoso/doc/spectreref/chap3_re_Quasi-Periodic_S-Parameter_Analysis_qpsp.html

use super::super::ports;
use super::{
    Carrier, counted, describe, frequency_sweep, is_literal_zero, max_sideband, spectre_array,
    unquoted,
};
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, SpectreSymbols, card_value,
    error, require_no_nodes, take_assignment,
};

/// Lower `psp` to `.PSP` or `hbsp` to `.HBSP`: the S-parameters of the ports
/// it lists, in its order, at every sideband within its `maxsideband=`.
///
/// RSpice's `.PSP` and `.HBSP` compute the S-parameters alone, so a deck
/// must say `donoise=no`.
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
    refuse_port_noise(&analysis, parameters, line)?;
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
    // Unspecified, a psp sweeps relative to each port's harmonic and an
    // hbsp sweeps the absolute frequency (CHECKED, sweeptype=).
    let relative = match take_assignment(parameters, "sweeptype") {
        None => carrier == Carrier::Shooting,
        Some(sweep) => match unquoted(&sweep.value).to_ascii_lowercase().as_str() {
            "relative" => true,
            "absolute" => false,
            "unspecified" => carrier == Carrier::Shooting,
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
    // Unsaid, 7 around a pss and the hb's harmonics around an hb (CHECKED,
    // maxsideband=).
    let bound = max_sideband(instance, symbols, parameters, line, carrier)?;
    // `portharmsvec=` gives each port its harmonic, in the order the analysis
    // numbers its ports; `harmsvec=` lists harmonics, among which Spectre
    // reads every translation. One of them must relate the ports to
    // harmonics (CHECKED). A one-tone portharmsvec= holds one harmonic for
    // each port: hbsp's "Must have a one-to-one correspondence with the
    // 'ports' vector", and psp's "portharmsvec set to [9 1] to examine a
    // down-converting mixer", whose S21 runs from 900 MHz at port 1 to
    // 100 MHz at port 2 around a 100 MHz pss.
    let port_count = ports::reported_ports(symbols, &numbers).len();
    let (written, harmonics) = match (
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
        (Some(listed), None) => {
            let values = spectre_array(&listed.value);
            if values.len() != port_count {
                return Err(error(
                    line,
                    format!(
                        "{analysis} lists {} in portharmsvec={} for its {}; give one harmonic \
                         for each port, in the order it numbers them",
                        counted(values.len(), "harmonic", "harmonics"),
                        listed.written,
                        counted(port_count, "port", "ports")
                    ),
                ));
            }
            (format!("portharmsvec={}", listed.written), values)
        }
        (None, Some(listed)) => (
            format!("harmsvec={}", listed.written),
            spectre_array(&listed.value),
        ),
        (None, None) => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives no portharmsvec= or harmsvec=, and Spectre's {master} \
                     needs one of them to relate its ports to harmonics; give portharmsvec= \
                     with a harmonic for each port, or harmsvec="
                ),
            ));
        }
    };
    // Spectre computes "all possible frequency-translating scattering
    // parameters associated with the specified harmonics", and "maxsideband
    // is only relevant to the noise computation features" (CHECKED, psp). The
    // card reports every port at every sideband of its window, each port
    // terminated in its resistance at every sideband as Spectre's port is, so
    // a window that holds each named harmonic holds every translation among
    // them; it widens past the bound to do so. A bound or harmonic written as
    // an expression is left to the card to evaluate.
    let farthest = harmonics
        .iter()
        .map(|harmonic| harmonic.trim().parse::<i64>().ok())
        .collect::<Option<Vec<_>>>()
        .and_then(|harmonics| {
            harmonics
                .into_iter()
                .max_by_key(|harmonic| harmonic.unsigned_abs())
        });
    let bound = match (farthest, bound.trim().parse::<u64>().ok()) {
        (Some(harmonic), Some(window)) if harmonic.unsigned_abs() > window => {
            let widest = harmonic.unsigned_abs();
            let kept = match carrier {
                Carrier::Shooting => None,
                Carrier::HarmonicBalance => symbols
                    .periodic
                    .preceding_harmonic_balance(instance, line)?
                    .harmonics[0]
                    .trim()
                    .parse::<u64>()
                    .ok(),
            };
            if let Some(kept) = kept.filter(|kept| widest > *kept) {
                return Err(error(
                    line,
                    format!(
                        "{analysis} places a port at harmonic {harmonic} with {written}, beyond \
                         the {kept} harmonics the hb before it keeps; give that hb \
                         maxharms=[{widest}] or more"
                    ),
                ));
            }
            widest.to_string()
        }
        _ => bound,
    };
    if !relative && !harmonics.iter().all(|harmonic| is_literal_zero(harmonic)) {
        return Err(error(
            line,
            format!(
                "{analysis} sweeps the absolute frequency at ports it places off harmonic zero \
                 with {written}; RSpice sweeps the offset from each port's harmonic, so give \
                 sweeptype=relative"
            ),
        ));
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

/// Refuse the port noise a Spectre `psp` or `hbsp` computes unless it gives
/// `donoise=no`: its `donoise=` is yes when unsaid (CHECKED), as a `qpsp`'s
/// is. RSpice's `.PSP` and `.HBSP` compute the S-parameters alone.
pub(super) fn refuse_port_noise(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<(), SpectreModelAdapterError> {
    let (reason, verb) = match take_assignment(parameters, "donoise") {
        Some(donoise) if unquoted(&donoise.value).eq_ignore_ascii_case("no") => return Ok(()),
        Some(donoise) => (
            format!(
                "gives donoise={}, which runs the noise analysis",
                donoise.written
            ),
            "give",
        ),
        None => (
            "gives no donoise=, and Spectre runs the noise analysis unless donoise=no".to_owned(),
            "add",
        ),
    };
    Err(error(
        line,
        format!(
            "{analysis} {reason}; RSpice's .PSP and .HBSP compute the S-parameters alone, \
             without the port noise, so {verb} donoise=no"
        ),
    ))
}
