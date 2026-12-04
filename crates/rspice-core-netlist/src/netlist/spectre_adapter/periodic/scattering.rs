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
/// Its port noise lowers onto the card's noise parameters, as
/// `ports::port_noise` says, between port 1 and port 2, or the `oprobe=`
/// port, each at the harmonic `portharmsvec=` gives it: Cadence's RF
/// analysis user guide (6.2, appendix L) reads the noise figure from the
/// source's "input harmonic" Ki at Ki f0 + f to the "output harmonic" Ko at
/// Ko f0 + f, f the relative sweep, and tells a user to "associate the
/// appropriate harmonic number to the input and the output port in the
/// portharmsvec parameter". A card's sideband k is at f + k f0, so each
/// harmonic is the sideband of the same number. The double-sideband noise
/// figure reads the source's image too. The guide's LO band is the two
/// harmonics' difference, Ko - Ki, and "The distance from the image band to
/// the LO band is the same as that from the LO band to the input band":
/// sideband Ki + 2 (Ko - Ki) = 2 Ko - Ki, the other input the LO carries to
/// Ko. Its example, input band 9, LO band 10 and image band 11, is Ki = -9
/// and Ko = 1. For an output at baseband, Ko = 0, the guide gives the
/// double-sideband figure equal to the single-sideband one, and the card
/// reads no image.
pub(in super::super) fn lower_spectre_periodic_scattering(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let master = instance.master.to_ascii_lowercase();
    let directive = match carrier {
        Carrier::Shooting => ".PSP",
        Carrier::HarmonicBalance => ".HBSP",
    };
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
    let noise = ports::port_noise(
        &analysis, &master, directive, symbols, &numbers, parameters, line,
    )?;
    if let Some(noisedata) = take_assignment(parameters, "noisedata")
        .filter(|value| !unquoted(&value.value).eq_ignore_ascii_case("no"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} writes port noise to its S-parameter file with noisedata={}; RSpice \
                 keeps the port noise with the run's results, so remove noisedata=",
                noisedata.written
            ),
        ));
    }
    // A port left out of the report still terminates the network, and the
    // card's noise parameters read its termination only while it is reported.
    let declared = ports::reported_ports(symbols, &[]).len();
    if noise.is_some() && !numbers.is_empty() && numbers.len() < declared {
        return Err(error(
            line,
            format!(
                "{analysis} computes port noise and lists {} of the circuit's {declared} ports in \
                 ports=; RSpice's {directive} reads port noise with every port listed, so list \
                 every port, or give donoise=no",
                numbers.len()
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
    let (written, harmonics, per_port) = match (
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
            (format!("portharmsvec={}", listed.written), values, true)
        }
        (None, Some(listed)) => (
            format!("harmsvec={}", listed.written),
            spectre_array(&listed.value),
            false,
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
    // The noise figure's input and output, each at its port's harmonic.
    let noise = match noise {
        None => None,
        Some(_) if !per_port => {
            return Err(error(
                line,
                format!(
                    "{analysis} computes port noise, whose figure reads port 1 and port 2 at the \
                     harmonics portharmsvec= gives them, and it places its ports with {written}; \
                     give portharmsvec= a harmonic for each port, or donoise=no"
                ),
            ));
        }
        Some(noise) => {
            let input = harmonics[0].clone();
            let output = harmonics[noise.output_position - 1].clone();
            Some((noise, input, output))
        }
    };
    // The image, sideband 2 Ko - Ki, when the harmonics are numbers. The
    // window widens to read it, but no further than an hb keeps harmonics;
    // past them the card reports no double-sideband figure.
    let image = noise.as_ref().and_then(|(_, input, output)| {
        let (input, output) = (
            input.trim().parse::<i64>().ok()?,
            output.trim().parse::<i64>().ok()?,
        );
        let image = 2 * output - input;
        (output != 0 && image != input).then_some(image)
    });
    let (bound, image) = match (image, bound.trim().parse::<u64>().ok()) {
        (Some(image), Some(window)) if image.unsigned_abs() > window => {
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
            if kept.is_some_and(|kept| image.unsigned_abs() > kept) {
                (bound, None)
            } else {
                (image.unsigned_abs().to_string(), Some(image))
            }
        }
        (Some(image), Some(_)) => (bound, Some(image)),
        _ => (bound, None),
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
    let mut card = format!("{directive} {sweep}");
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
    card.push_str(&format!(" MAXSIDEBAND={}", card_value(&bound)));
    if let Some((noise, input, output)) = noise {
        card.push_str(&format!(
            " DONOISE=YES NOISEIN=1 NOISEOUT={}",
            noise.output_position
        ));
        for (key, harmonic) in [("NOISEINSIDEBAND", &input), ("NOISEOUTSIDEBAND", &output)] {
            if !is_literal_zero(harmonic) {
                card.push_str(&format!(" {key}={}", card_value(harmonic)));
            }
        }
        if let Some(image) = image {
            card.push_str(&format!(" IMAGESIDEBAND={image}"));
        }
        card.push_str(&format!(" TREF={} TUNUSED=PORTS", noise.reference));
    }
    card.push_str(&format!(" FROM={}", carrier.selector()));
    Ok(card)
}
