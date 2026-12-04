//! Spectre's quasi-periodic analyses: `qpss` onto `.QPSS`, and the `qpac`,
//! `qpnoise`, `qpxf` and `qpsp` after it onto `.QPAC`, `.QPNOISE`, `.QPXF`
//! and `.QPSP`.
//!
//! A `qpss` names its tones in `funds=`, the first being the large tone, and
//! keeps each tone's `maxharms=`, 1 when unsaid. Spectre integrates the large
//! tone in time, so the small-signal analyses after it read that tone's
//! sidebands out to their own `clockmaxharm=`, 7 when unsaid. `.QPSS` solves
//! every tone by harmonic balance, so it keeps the large tone's harmonics out
//! to the widest `clockmaxharm=` of the analyses that follow it, doubling
//! them until the sidebands within that count agree to Spectre's default
//! relative tolerance (`HARMSTOL=`), and each
//! analysis reads the large tone's sidebands within its `clockmaxharm=` and
//! every other tone's within the `qpss`'s `maxharms=`, numbering them as the
//! several-tone `hb` analyses do.

use super::super::ports;
use super::{
    DEFAULT_CLOCK_MAX_HARMONIC, Lattice, NoiseEnds, QUASI_PERIODIC_DEFAULT_HARMONICS,
    check_noise_parts, check_reference_option, check_stimuli, counted, describe, frequency_sweep,
    hb_tones, is_literal_zero, lower_quasi_periodic_ac, lower_quasi_periodic_noise,
    lower_quasi_periodic_transfer, noise_input, noise_output, noise_reference, spectre_array,
    transfer_output, tuple_text, unquoted,
};
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, SpectreSymbols, card_value,
    error, require_no_nodes, take_assignment,
};

/// Lower `qpss` to `.QPSS`.
///
/// Each tone is a fundamental `funds=` names, at the frequency of the sources
/// declaring it with `fundname=`. `.QPSS` clocks each source by its own
/// frequency, so the card names no source.
pub(in super::super) fn lower_spectre_qpss(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    if !instance.nodes.is_empty() {
        return Err(error(
            line,
            format!(
                "{analysis} names oscillator nodes, and RSpice reads a Spectre qpss of driven \
                 tones only; state the oscillator in SPICE as .QPSS with OSCTONE= and OSCNODE="
            ),
        ));
    }
    for name in ["harmonicbalance", "flexbalance"] {
        if let Some(choice) = take_assignment(parameters, name)
            .filter(|choice| !unquoted(&choice.value).eq_ignore_ascii_case("no"))
        {
            return Err(error(
                line,
                format!(
                    "{analysis} gives {name}={}, which solves every tone by harmonic balance as \
                     Spectre's hb does; write it as an hb with the same funds= and maxharms=",
                    choice.written
                ),
            ));
        }
    }
    if let Some(tstab) =
        take_assignment(parameters, "tstab").filter(|tstab| !is_literal_zero(&tstab.value))
    {
        return Err(error(
            line,
            format!(
                "{analysis} gives tstab={}, a transient before the steady state; RSpice's .QPSS \
                 solves the steady state directly, so remove tstab=",
                tstab.written
            ),
        ));
    }
    if let Some(frequencies) = take_assignment(parameters, "fundfreqs") {
        return Err(error(
            line,
            format!(
                "{analysis} gives fundfreqs={}, and a qpss reads each tone's frequency from the \
                 sources naming it with fundname=; remove fundfreqs= and name the tones in funds=",
                frequencies.written
            ),
        ));
    }
    let tones = hb_tones(instance, &symbols.periodic, parameters, line)?;
    if tones.len() < 2 {
        return Err(error(
            line,
            format!(
                "{analysis} solves one tone, and RSpice's .QPSS solves two or more; analyse one \
                 tone with pss or hb"
            ),
        ));
    }
    let harmonics = match take_assignment(parameters, "maxharms") {
        Some(assignment) => {
            let harmonics = spectre_array(&assignment.value);
            if harmonics.len() != tones.len() {
                return Err(error(
                    line,
                    format!(
                        "{analysis} lists {} in maxharms= for {}; give one for each",
                        counted(harmonics.len(), "harmonic count", "harmonic counts"),
                        counted(tones.len(), "fundamental", "fundamentals")
                    ),
                ));
            }
            harmonics
        }
        None => vec![QUASI_PERIODIC_DEFAULT_HARMONICS.to_owned(); tones.len()],
    };
    let kept = symbols
        .periodic
        .kept_quasi_periodic_harmonics(line, &harmonics);
    let frequencies = tones
        .iter()
        .map(|(frequency, _)| card_value(frequency))
        .collect::<Vec<_>>()
        .join(" ");
    // Spectre integrates the large tone in time, which resolves all its
    // harmonics; `.QPSS` keeps the count it starts from only once the
    // sidebands within it agree with twice as many to Spectre's default
    // relative tolerance.
    Ok(format!(
        ".QPSS {frequencies} HARMS={} HARMSTOL={SPECTRE_DEFAULT_RELTOL}",
        tuple_text(&kept)
    ))
}

/// Spectre's default relative tolerance, which its time integration of a
/// qpss's large tone resolves that tone's harmonics to.
const SPECTRE_DEFAULT_RELTOL: &str = "1e-3";

/// The lattice a `qpac`, `qpnoise` or `qpxf` reads around the `qpss` before
/// it: the large tone's sidebands within its `clockmaxharm=`, and every other
/// tone's within the `qpss`'s `maxharms=`.
fn quasi_periodic_lattice(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<Lattice, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let qpss = symbols.periodic.preceding_quasi_periodic(instance, line)?;
    if let Some(listed) = take_assignment(parameters, "sidevec") {
        return Err(error(
            line,
            format!(
                "{analysis} lists its sidebands in sidevec={}; RSpice reads the large tone's \
                 sidebands within clockmaxharm= and every other tone's within the qpss's \
                 maxharms=, so remove sidevec= and bound the large tone with clockmaxharm=",
                listed.written
            ),
        ));
    }
    let first = take_assignment(parameters, "clockmaxharm").map_or_else(
        || DEFAULT_CLOCK_MAX_HARMONIC.to_owned(),
        |bound| bound.value,
    );
    Ok(Lattice {
        harmonics: qpss.harmonics,
        master: "qpss",
        named: "a qpss",
        first,
        bound: "clockmaxharm",
    })
}

/// Lower `qpac` to `.QPAC`.
///
/// It drives the source carrying `pacmag=`, as a `pac` does, and reports
/// every node at each sideband it reads, against the output frequency of
/// each, which is Spectre's `freqaxis=absout`.
pub(in super::super) fn lower_spectre_qpac(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    require_no_nodes(instance, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    let drive = symbols.periodic.drive(instance, line)?;
    if let Some(axis) = take_assignment(parameters, "freqaxis")
        .filter(|axis| !unquoted(&axis.value).eq_ignore_ascii_case("absout"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} gives freqaxis={}; RSpice reports each sideband against its own \
                 output frequency, which is Spectre's freqaxis=absout, so give absout or remove \
                 freqaxis=",
                axis.written
            ),
        ));
    }
    let lattice = quasi_periodic_lattice(instance, symbols, parameters, line)?;
    lower_quasi_periodic_ac(instance, &lattice, drive, parameters, &sweep, line)
}

/// Lower `qpnoise` to `.QPNOISE`.
///
/// The output is its node or node pair; `iprobe=` refers the noise to a
/// source, at the sideband vector `refsideband=` names, counted from the
/// output.
pub(in super::super) fn lower_spectre_qpnoise(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let output = noise_output(&analysis, instance, parameters, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    check_reference_option(&analysis, parameters, line)?;
    check_noise_parts(&analysis, parameters, false, line)?;
    let input = take_assignment(parameters, "iprobe")
        .map(|input| noise_input(&analysis, symbols, &input.value, line))
        .transpose()?;
    let reference = noise_reference(&analysis, parameters, input.is_some(), line)?;
    let lattice = quasi_periodic_lattice(instance, symbols, parameters, line)?;
    let ends = NoiseEnds {
        output,
        input,
        reference,
    };
    lower_quasi_periodic_noise(instance, &lattice, parameters, &sweep, ends, line)
}

/// Lower `qpxf` to `.QPXF` with `SOURCES=ALL`.
///
/// It reads the transfer from every independent source, at each input
/// sideband, into its node or node pair, or into the current through the
/// source `probe=` names. `.QPXF` states each transfer against its output
/// frequency, and Spectre's qpxf states it against the absolute input
/// frequency unless `freqaxis=out`, so a deck must say `out`.
pub(in super::super) fn lower_spectre_qpxf(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let output = transfer_output(&analysis, instance, symbols, parameters, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    check_stimuli(&analysis, parameters, line)?;
    let Some(axis) = take_assignment(parameters, "freqaxis") else {
        return Err(error(
            line,
            format!(
                "{analysis} gives no freqaxis=, so Spectre states its transfers against the \
                 absolute input frequency, freqaxis=absin; RSpice states a several-tone transfer \
                 against its output frequency, so give freqaxis=out"
            ),
        ));
    };
    let lattice = quasi_periodic_lattice(instance, symbols, parameters, line)?;
    lower_quasi_periodic_transfer(
        instance,
        &lattice,
        parameters,
        &sweep,
        &output,
        Some(axis),
        line,
    )
}

/// Lower `qpsp` to `.QPSP`: the S-parameters of the ports it lists, in its
/// order, each read at the swept frequency.
///
/// RSpice reads the S-parameters of a Spectre `qpsp` alone. Spectre's `qpsp`
/// also reads port noise unless `donoise=no`, so a deck must say so, and
/// `portharmsvec=` must put every port at sideband zero, which is what
/// `.QPSP` reads.
pub(in super::super) fn lower_spectre_qpsp(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    require_no_nodes(instance, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    symbols.periodic.preceding_quasi_periodic(instance, line)?;
    let numbers = ports::qpsp_ports(instance, symbols, parameters, line)?;
    match take_assignment(parameters, "donoise") {
        Some(donoise) if unquoted(&donoise.value).eq_ignore_ascii_case("no") => {}
        Some(donoise) => {
            return Err(error(
                line,
                format!(
                    "{analysis} reads port noise with donoise={}; RSpice reads the S-parameters \
                     of a Spectre qpsp alone, so give donoise=no",
                    donoise.written
                ),
            ));
        }
        None => {
            return Err(error(
                line,
                format!(
                    "{analysis} reads port noise, as Spectre's qpsp does unless it gives \
                     donoise=no; RSpice reads the S-parameters of a Spectre qpsp alone, so add \
                     donoise=no"
                ),
            ));
        }
    }
    // Spectre bounds only the noise computation with it.
    let _ = take_assignment(parameters, "clockmaxharm");
    if let Some(probe) =
        take_assignment(parameters, "oprobe").or_else(|| take_assignment(parameters, "iprobe"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} names a noise probe with {}={}; RSpice reads the S-parameters of a \
                 Spectre qpsp alone, so remove {}=",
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
                 a Spectre qpsp alone, so remove noisedata=",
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
                 S-parameters from a Spectre qpsp, so remove mode=",
                mode.written
            ),
        ));
    }
    if let Some(sidebands) = take_assignment(parameters, "harmsvec") {
        return Err(error(
            line,
            format!(
                "{analysis} adds the sidebands harmsvec={} to its ports; RSpice's .QPSP reads \
                 every port at the swept frequency, sideband zero, so remove harmsvec=",
                sidebands.written
            ),
        ));
    }
    // Spectre's documentation names no sideband for a port that
    // `portharmsvec=` leaves unsaid, so the deck must say zero.
    match take_assignment(parameters, "portharmsvec") {
        Some(sidebands)
            if !spectre_array(&sidebands.value)
                .iter()
                .all(|sideband| is_literal_zero(sideband)) =>
        {
            return Err(error(
                line,
                format!(
                    "{analysis} reads its ports at the sidebands portharmsvec={} names; RSpice's \
                     .QPSP reads every port at the swept frequency, sideband zero, so give \
                     portharmsvec= zeros",
                    sidebands.written
                ),
            ));
        }
        Some(_) => {}
        None => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives no portharmsvec=, and Spectre's documentation does not say \
                     which sideband a qpsp reads its ports at without one; RSpice's .QPSP reads \
                     every port at the swept frequency, so list the ports in ports= and give \
                     portharmsvec= a zero for each tone at each port"
                ),
            ));
        }
    }
    // With every port at sideband zero, a sweep relative to the port sideband
    // is an absolute one, and the input, output and absolute input
    // frequencies are one frequency.
    if let Some(sweep) = take_assignment(parameters, "sweeptype").filter(|sweep| {
        !["absolute", "relative", "unspecified"]
            .iter()
            .any(|kind| unquoted(&sweep.value).eq_ignore_ascii_case(kind))
    }) {
        return Err(error(
            line,
            format!(
                "{analysis} gives sweeptype={}; RSpice reads absolute, relative or unspecified",
                sweep.written
            ),
        ));
    }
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
    let mut card = format!(".QPSP {sweep}");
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
    card.push_str(" FROM=QPSS");
    Ok(card)
}
