//! Expressions in an analysis's number fields.
//!
//! A time, a frequency, a level or a count may be typed as an expression of
//! the test's design variables, and is stored in braces, as a part's value
//! is: `{tstop}`, or `1u, {2*tstop}` in a list. Whatever runs, sizes or
//! checks an analysis reads a copy of its settings in which each of them is
//! the number it stands for at one point of the run ([`work_out`]), so
//! nothing after that has to know about expressions.

use rspice_core::netlist::expr::{Expr, parse_expression};
use rspice_results::spice_value::parse_spice_value_checked;

use crate::analysis_draft::AnalysisDraft;
use crate::design_variable_resolution::parameters_named_in;
use crate::drafts::{AcSetup, FrequencySweepDraft};
use crate::field_refusal::{FieldRefusal, sweep_point_label};
use crate::periodic_network_draft::PeriodicNetworkNoiseDraft;
use crate::small_signal_at::SmallSignalAt;
use crate::small_signal_sweep::VariableSweep;

/// A field whose expression gives no number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    /// The field, by the label its form shows.
    pub field: &'static str,
    /// What is typed in it.
    pub text: String,
    /// Why it gives no number, as a sentence.
    pub reason: String,
}

/// Whether `text` holds an expression: anything between braces.
#[must_use]
pub fn holds_expression(text: &str) -> bool {
    text.contains('{')
}

/// Whether any number field of `draft` holds an expression, finished or not.
#[must_use]
pub fn reads_expressions(draft: &AnalysisDraft) -> bool {
    let mut reads = false;
    number_fields(&mut draft.clone(), &mut |_, text| {
        reads |= holds_expression(text);
    });
    reads
}

/// Every expression in `draft`'s number fields, without its braces, in the
/// order the fields are listed.
#[must_use]
pub fn expressions_in(draft: &AnalysisDraft) -> Vec<String> {
    let mut expressions = Vec::new();
    let mut copy = draft.clone();
    number_fields(&mut copy, &mut |_, text| {
        if holds_expression(text) {
            expressions.extend(expressions_of(text).into_iter().map(str::to_owned));
        }
    });
    expressions
}

/// Every expression `text` holds, without its braces; none where a brace has
/// no partner.
pub(crate) fn expressions_of(text: &str) -> Vec<&str> {
    pieces(text)
        .into_iter()
        .flatten()
        .filter_map(|piece| match piece {
            Piece::Expression(expression) => Some(expression),
            Piece::Plain(_) => None,
        })
        .collect()
}

/// `text` with each of its expressions that `rewrite` changes, or `None`
/// where it changes none.
pub(crate) fn with_expressions(
    text: &str,
    rewrite: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut changed = false;
    let mut rewritten = String::with_capacity(text.len());
    for piece in pieces(text).ok()? {
        match piece {
            Piece::Plain(plain) => rewritten.push_str(plain),
            Piece::Expression(expression) => {
                let after = rewrite(expression);
                changed |= after.is_some();
                rewritten.push('{');
                rewritten.push_str(after.as_deref().unwrap_or(expression));
                rewritten.push('}');
            }
        }
    }
    changed.then_some(rewritten)
}

/// Put braces around every expression `draft`'s number fields hold without
/// them, one by one where a field lists several values with commas.
pub fn brace_expressions(draft: &mut AnalysisDraft) {
    number_fields(draft, &mut |_, text| {
        if let Some(braced) = braced(text) {
            *text = braced;
        }
    });
}

/// Whether `typed`, what stands in a number field, is an expression, in
/// braces or not.
///
/// # Errors
///
/// Why what is in braces does not read as one.
pub fn is_typed_expression(typed: &str) -> Result<bool, String> {
    if !typed.contains(['{', '}']) {
        return Ok(is_expression(typed));
    }
    worked_out_text(typed, &mut |expression| {
        parse_expression(expression)
            .map(|_| 1.0)
            .map_err(|error| format!("{{{expression}}} does not read: {error}"))
    })
    .map(|_| true)
}

/// Whether `text` is an expression of names or operators, and no number.
fn is_expression(text: &str) -> bool {
    fn is_a_number(expression: &Expr) -> bool {
        match expression {
            Expr::Number(_) | Expr::ComplexNumber(_) | Expr::StringLiteral(_) => true,
            Expr::UnaryOp { operand, .. } => is_a_number(operand),
            _ => false,
        }
    }
    let text = text.trim();
    // The word a field leaves its value to the analysis with is no name.
    !text.eq_ignore_ascii_case("auto")
        && parse_spice_value_checked(text).is_err()
        && parse_expression(text).is_ok_and(|expression| !is_a_number(&expression))
}

/// `text` with braces around what is an expression and has none, or `None`
/// where nothing is.
fn braced(text: &str) -> Option<String> {
    let typed = text.trim();
    if !holds_expression(typed) && is_expression(typed) {
        return Some(format!("{{{typed}}}"));
    }
    let mut changed = false;
    let entries = entries(typed)
        .into_iter()
        .map(|entry| {
            if holds_expression(entry) || !is_expression(entry) {
                return entry.to_owned();
            }
            changed = true;
            format!("{{{entry}}}")
        })
        .collect::<Vec<_>>();
    changed.then(|| entries.join(", "))
}

/// What the commas outside every bracket of `text` part it into.
fn entries(text: &str) -> Vec<&str> {
    let mut depth = 0_i32;
    text.split(|character: char| {
        match character {
            '(' | '{' => depth += 1,
            ')' | '}' => depth -= 1,
            _ => {}
        }
        depth == 0 && character == ','
    })
    .map(str::trim)
    .collect()
}

/// Every name `draft`'s number fields read, each once, as it is typed.
#[must_use]
pub fn names_read_by(draft: &AnalysisDraft) -> Vec<String> {
    let mut names = Vec::<String>::new();
    for name in expressions_in(draft)
        .iter()
        .flat_map(|expression| parameters_named_in(expression))
    {
        if !names.iter().any(|held| held.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// Put the number `value` gives for each expression in `draft`'s number
/// fields in the expression's place. A field one of whose expressions gives
/// none keeps its text, which reads as no number, and is listed with why.
pub fn work_out(
    draft: &mut AnalysisDraft,
    value: &mut dyn FnMut(&str) -> Result<f64, String>,
) -> Vec<Unreadable> {
    let mut unreadable = Vec::new();
    number_fields(draft, &mut |field, text| {
        if !holds_expression(text) {
            return;
        }
        match worked_out_text(text, value) {
            Ok(worked_out) => *text = worked_out,
            Err(reason) => unreadable.push(Unreadable {
                field,
                text: text.clone(),
                reason,
            }),
        }
    });
    unreadable
}

/// `refusals`, with the reason a field's expression gives no number in place
/// of the one that says its text is none. A field the analysis does not read
/// is not refused, so its expression is not either.
#[must_use]
pub fn with_reasons(refusals: Vec<FieldRefusal>, unreadable: &[Unreadable]) -> Vec<FieldRefusal> {
    if unreadable.is_empty() {
        return refusals;
    }
    refusals
        .into_iter()
        .map(|refusal| match refusal.field {
            Some(field) => match unreadable.iter().find(|held| held.field == field) {
                Some(held) => FieldRefusal::at(field, held.reason.clone()),
                None => refusal,
            },
            None => match unreadable
                .iter()
                .find(|held| refusal.reason.contains(held.text.trim()))
            {
                Some(held) => FieldRefusal::whole(format!("{}: {}", held.field, held.reason)),
                None => refusal,
            },
        })
        .collect()
}

/// `text` with each of its expressions replaced by the number `value` gives
/// for it.
///
/// # Errors
///
/// Why the text stands for no number.
pub fn worked_out_text(
    text: &str,
    value: &mut dyn FnMut(&str) -> Result<f64, String>,
) -> Result<String, String> {
    let pieces = pieces(text)?;
    let mut worked_out = String::with_capacity(text.len());
    for (position, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Plain(plain) => worked_out.push_str(plain),
            Piece::Expression(expression) => {
                let before = position.checked_sub(1).and_then(|at| pieces.get(at));
                let after = pieces.get(position + 1);
                let joined = before.is_some_and(|piece| piece.ends_in_a_word())
                    || after.is_some_and(|piece| piece.starts_with_a_word());
                if joined {
                    return Err(format!(
                        "Write the whole value inside the braces of {{{expression}}}."
                    ));
                }
                let number = value(expression)?;
                if !number.is_finite() {
                    return Err(format!("{{{expression}}} does not give a number."));
                }
                worked_out.push_str(&whole_if_near(number).to_string());
            }
        }
    }
    Ok(worked_out)
}

/// `number`, or the whole number it is but for the last digits an expression
/// loses: three times 0.1 over 0.1 counts three.
fn whole_if_near(number: f64) -> f64 {
    let whole = number.round();
    if (number - whole).abs() <= 4.0 * f64::EPSILON * number.abs() {
        // Never the negative zero a text would show.
        whole + 0.0
    } else {
        number
    }
}

/// A part of a field's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    Plain(&'a str),
    /// What stands between a pair of braces.
    Expression(&'a str),
}

impl Piece<'_> {
    fn ends_in_a_word(self) -> bool {
        match self {
            Self::Plain(text) => text.chars().next_back().is_some_and(in_a_word),
            Self::Expression(_) => true,
        }
    }

    fn starts_with_a_word(self) -> bool {
        match self {
            Self::Plain(text) => text.chars().next().is_some_and(in_a_word),
            Self::Expression(_) => true,
        }
    }
}

/// Whether `character` beside a brace makes one value of what stands on both
/// sides of it. A sign does too: `-{x}` is written `{-x}`.
fn in_a_word(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '.' | '_' | '-' | '+' | '%')
}

fn pieces(text: &str) -> Result<Vec<Piece<'_>>, String> {
    let mut pieces = Vec::new();
    let mut depth = 0_usize;
    let mut from = 0;
    for (at, character) in text.char_indices() {
        match character {
            '{' => {
                if depth == 0 {
                    if from < at {
                        pieces.push(Piece::Plain(&text[from..at]));
                    }
                    from = at + 1;
                }
                depth += 1;
            }
            '}' if depth == 0 => return Err(unpaired(text)),
            '}' => {
                depth -= 1;
                if depth == 0 {
                    pieces.push(Piece::Expression(text[from..at].trim()));
                    from = at + 1;
                }
            }
            _ => {}
        }
    }
    if depth > 0 {
        return Err(unpaired(text));
    }
    if from < text.len() {
        pieces.push(Piece::Plain(&text[from..]));
    }
    Ok(pieces)
}

fn unpaired(text: &str) -> String {
    format!("A brace in {} has no partner.", text.trim())
}

pub(crate) type Visit<'v> = dyn FnMut(&'static str, &mut String) + 'v;

/// Show `visit` every field of `draft` that holds a number or a list of
/// numbers, with the label its form shows and its refusals name. A field that
/// holds a name, a choice or an integer tuple is not one of them.
pub(crate) fn number_fields(draft: &mut AnalysisDraft, visit: &mut Visit<'_>) {
    match draft {
        AnalysisDraft::OperatingPoint(d) => visit("Temperature", &mut d.temperature),
        AnalysisDraft::Transient(d) => {
            visit("Stop time", &mut d.stop);
            visit("Step time", &mut d.step);
            visit("Start time", &mut d.start);
            visit("Max step", &mut d.max_step);
            visit("Max frequency", &mut d.noise.fmax);
            visit("Min frequency", &mut d.noise.fmin);
            visit("Seed", &mut d.noise.seed);
            visit("Scale", &mut d.noise.scale);
            visit("Tolerance", &mut d.steady.tolerance);
            visit("Delay", &mut d.steady.delay);
            visit("Cycles", &mut d.steady.cycles);
            if let Some(interval) = d
                .checkpoint
                .as_mut()
                .and_then(|checkpoint| checkpoint.interval.as_mut())
            {
                visit("Save state every", interval);
            }
            for file in &mut d.wave_files {
                visit("WAV files", &mut file.bits);
                visit("WAV files", &mut file.rate);
            }
        }
        AnalysisDraft::Ac(d) => ac_band(d, visit),
        AnalysisDraft::DcSweep(d) => {
            visit("Start", &mut d.start);
            visit("Stop", &mut d.stop);
            visit("Step", &mut d.step);
            visit("Values", &mut d.values);
            visit(dc_points_label(d.mode, false), &mut d.points);
            visit("Start 2", &mut d.start2);
            visit("Stop 2", &mut d.stop2);
            visit("Step 2", &mut d.step2);
            visit("Values 2", &mut d.values2);
            visit(dc_points_label(d.mode2, true), &mut d.points2);
        }
        AnalysisDraft::Noise(d) => {
            visit("Start", &mut d.fstart);
            visit("Stop", &mut d.fstop);
            visit(
                sweep_point_label(d.sweep.selection_index().unwrap_or(usize::MAX)),
                &mut d.points,
            );
            visit("Spacing", &mut d.explicit_frequencies);
            transient_times(&mut d.at, visit);
            variable_sweep(d.over.as_mut(), visit);
        }
        AnalysisDraft::PoleZero(d) => transient_times(&mut d.at, visit),
        AnalysisDraft::Sensitivity(d) => {
            visit("Start", &mut d.ac_freq);
            visit("Stop", &mut d.ac_stop);
            visit(sweep_point_label(d.ac_sweep_idx), &mut d.ac_points);
            transient_times(&mut d.at, visit);
        }
        AnalysisDraft::Pss(d) => {
            visit("Fundamental", &mut d.fund_freq);
            visit("Stabilization cycles", &mut d.tstab_periods);
            visit("Stabilization time", &mut d.tstab);
            visit("Max iterations", &mut d.max_iterations);
            visit("Absolute tolerance", &mut d.abstol);
            visit("Damping", &mut d.damping);
            visit("Max period change", &mut d.max_period_change);
            visit("Shooting points", &mut d.points_per_period);
            visit("Period tolerance", &mut d.tolerance);
            visit("Save harmonics", &mut d.num_harmonics);
        }
        AnalysisDraft::Stb(d) | AnalysisDraft::Pstb(d) | AnalysisDraft::Hbstb(d) => {
            visit("Start", &mut d.start_freq);
            visit("Stop", &mut d.stop_freq);
            visit(sweep_point_label(d.sweep_type_idx), &mut d.num_points);
        }
        AnalysisDraft::HarmonicBalance(d) => {
            visit("Fundamental", &mut d.fundamental);
            visit("Harmonics", &mut d.harmonics);
            visit("Oversample", &mut d.oversample);
            visit("Mixing order", &mut d.max_mixing_order);
            visit("Relative tolerance", &mut d.reltol);
            visit("Absolute tolerance", &mut d.abstol);
            visit("Max iterations", &mut d.maxiter);
            visit("Damping", &mut d.damping);
            visit("Damping floor", &mut d.min_damping);
            visit("GMRES restart", &mut d.gmres_restart);
            visit("Collocation points", &mut d.collocation_points);
            for tone in &mut d.additional_tones {
                visit("Frequency", &mut tone.frequency);
                visit("Harmonics", &mut tone.harmonics);
            }
        }
        AnalysisDraft::SParameter(d) => {
            visit("Start", &mut d.start_freq);
            visit("Stop", &mut d.stop_freq);
            visit(sweep_point_label(d.sweep_type_idx), &mut d.num_points);
            visit("Z0", &mut d.z0);
            for port in &mut d.ports {
                visit("Ports", &mut port.z0);
            }
        }
        AnalysisDraft::Pac(d) | AnalysisDraft::Hbac(d) => {
            visit("Start", &mut d.start_freq);
            visit("Stop", &mut d.stop_freq);
            visit(sweep_point_label(d.sweep_type_idx), &mut d.num_points);
            visit("Max sideband", &mut d.max_sideband);
            visit("Sideband min", &mut d.sideband_min);
            visit("Sideband max", &mut d.sideband_max);
            visit("Relative tolerance", &mut d.reltol);
            visit("Absolute tolerance", &mut d.abstol);
            visit("Magnitude", &mut d.pac_magnitude);
            visit("From harmonic", &mut d.relative_harmonic);
        }
        AnalysisDraft::Pnoise(d) => {
            visit("Start", &mut d.start_freq);
            visit("Stop", &mut d.stop_freq);
            visit(sweep_point_label(d.sweep_type_idx), &mut d.num_points);
            visit("Max sideband", &mut d.max_sideband);
            visit("Input sideband", &mut d.input_sideband);
            visit("Output sideband", &mut d.output_sideband);
            visit("Sampling", &mut d.sampling.phase);
            visit("Sampling", &mut d.sampling.periods);
            for edge in [&mut d.sampling.edge, &mut d.sampling.reference_edge] {
                visit("Sampling", &mut edge.threshold);
                visit("Sampling", &mut edge.occurrence);
                visit("Sampling", &mut edge.phase_tolerance);
                visit("Sampling", &mut edge.minimum_slew);
            }
        }
        AnalysisDraft::Pxf(d) => {
            visit("Start", &mut d.start_freq);
            visit("Stop", &mut d.stop_freq);
            visit(sweep_point_label(d.sweep_type_idx), &mut d.num_points);
            visit("Out sideband", &mut d.output_sideband);
            visit("In sideband", &mut d.input_sideband);
            visit("Max sideband", &mut d.max_sideband);
            visit("Relative tolerance", &mut d.reltol);
            visit("Absolute tolerance", &mut d.abstol);
        }
        AnalysisDraft::TransferFunction(d) => ac_band(&mut d.band, visit),
        AnalysisDraft::Envelope(d) => {
            visit("Carrier tones", &mut d.carrier_tones);
            visit("Envelope stop", &mut d.stop_time);
            visit("Envelope step", &mut d.envelope_step);
            visit("Harmonic order", &mut d.harmonic_order);
            envelope_initialization(&mut d.initialization, visit);
            envelope_multirate(&mut d.multirate, visit);
        }
        AnalysisDraft::Fourier(d) => {
            visit("Fundamental", &mut d.fundamental);
            visit("Harmonics", &mut d.harmonics);
            visit("Periods", &mut d.periods);
            visit("From", &mut d.start_time);
            visit("To", &mut d.stop_time);
        }
        AnalysisDraft::Disto(d) => {
            ac_band(&mut d.sweep, visit);
            visit("f2/f1", &mut d.f2_over_f1);
        }
        AnalysisDraft::Qpss(d) => {
            visit("Tone frequencies", &mut d.tones);
            visit("Harmonic orders", &mut d.harmonics);
            visit("Max iterations", &mut d.max_iterations);
            visit("Relative tolerance", &mut d.relative_tolerance);
            visit("Current tolerance (A)", &mut d.current_absolute_tolerance);
            visit("Voltage tolerance (V)", &mut d.voltage_absolute_tolerance);
            visit("Maximum backtracks", &mut d.max_backtracks);
            visit("Krylov restart vectors", &mut d.krylov_restart);
            visit("Maximum restart cycles", &mut d.krylov_cycles);
            visit("Linear relative tolerance", &mut d.linear_tolerance);
            visit("Mixing order (blank: full grid)", &mut d.max_mixing_order);
            visit("Oversampling per tone", &mut d.oversample);
            visit("Collocation points (optional)", &mut d.collocation_points);
            visit("Free tone number", &mut d.oscillator_tone);
            visit("Startup amplitude (V peak)", &mut d.oscillator_amplitude);
            visit(
                "Minimum oscillation (V peak)",
                &mut d.oscillator_minimum_amplitude,
            );
            visit(
                "Maximum relative frequency step",
                &mut d.oscillator_frequency_step,
            );
            visit("Additional startup seeds", &mut d.oscillator_seeds);
        }
        AnalysisDraft::Hbsp(d) | AnalysisDraft::Psp(d) => {
            frequency_band(&mut d.sweep, visit);
            for port in &mut d.ports {
                visit("Ports", &mut port.z0);
            }
            visit("Max sideband", &mut d.max_sideband);
            visit("Relative tolerance", &mut d.reltol);
            visit("Absolute tolerance", &mut d.abstol);
            network_noise(&mut d.noise, visit);
        }
        AnalysisDraft::Hbnoise(d) => {
            frequency_band(&mut d.sweep, visit);
            visit("Input sideband", &mut d.input_sideband);
            visit("Output sideband", &mut d.output_sideband);
            visit("Reference temperature (K)", &mut d.reference_temperature);
            visit("Max sideband", &mut d.max_sideband);
        }
        AnalysisDraft::Qpac(d) => {
            frequency_band(&mut d.sweep, visit);
            visit("Explicit probe offsets (optional)", &mut d.explicit_offsets);
            visit("Drive magnitude (V or A)", &mut d.magnitude);
            visit("Drive phase (degrees)", &mut d.phase_degrees);
            visit("Krylov restart vectors", &mut d.krylov_restart);
            visit("Krylov restart cycles", &mut d.krylov_cycles);
            visit("Relative equation tolerance", &mut d.linear_tolerance);
            visit(
                "Absolute current tolerance (A)",
                &mut d.current_absolute_tolerance,
            );
            visit(
                "Absolute voltage tolerance (V)",
                &mut d.voltage_absolute_tolerance,
            );
        }
        AnalysisDraft::Qpnoise(d) => {
            frequency_band(&mut d.sweep, visit);
            visit(
                "Explicit frequencies (Hz, optional)",
                &mut d.explicit_frequencies,
            );
            visit("Band start (Hz, optional)", &mut d.band_start);
            visit("Band stop (Hz, optional)", &mut d.band_stop);
            visit("Reference temperature (K)", &mut d.reference_temperature);
            visit("Krylov restart vectors", &mut d.krylov_restart);
            visit("Krylov restart cycles", &mut d.krylov_cycles);
            visit("Relative adjoint tolerance", &mut d.linear_tolerance);
        }
        AnalysisDraft::Qpxf(d) => {
            frequency_band(&mut d.sweep, visit);
            visit(
                "Explicit frequencies (Hz, optional)",
                &mut d.explicit_frequencies,
            );
            visit(
                "Group-delay magnitude floor",
                &mut d.group_delay_magnitude_floor,
            );
            visit("Krylov restart vectors", &mut d.krylov_restart);
            visit("Krylov restart cycles", &mut d.krylov_cycles);
            visit("Relative adjoint tolerance", &mut d.linear_tolerance);
        }
        AnalysisDraft::Qpsp(d) => {
            frequency_band(&mut d.sweep, visit);
            visit("Explicit offsets (Hz, optional)", &mut d.explicit_offsets);
            visit("Krylov restart vectors", &mut d.krylov_restart);
            visit("Krylov restart cycles", &mut d.krylov_cycles);
            visit("Relative equation tolerance", &mut d.linear_tolerance);
            visit(
                "Absolute current tolerance (A)",
                &mut d.current_absolute_tolerance,
            );
            visit(
                "Absolute voltage tolerance (V)",
                &mut d.voltage_absolute_tolerance,
            );
            network_noise(&mut d.noise, visit);
        }
        AnalysisDraft::DcMismatch(d) => {
            visit(
                "Moment relative tolerance",
                &mut d.moment_relative_tolerance,
            );
            visit("Maximum moment points", &mut d.moment_max_points);
            visit("Sigma multiplier", &mut d.sigma_multiplier);
            visit("Contributor limit", &mut d.contributor_limit);
            visit("Share threshold", &mut d.share_threshold);
        }
        AnalysisDraft::AcMismatch(d) => {
            ac_band(&mut d.sweep, visit);
            visit(
                "Moment relative tolerance",
                &mut d.moment_relative_tolerance,
            );
            visit("Maximum moment points", &mut d.moment_max_points);
            visit("Sigma multiplier", &mut d.sigma_multiplier);
            visit("Contributor limit", &mut d.contributor_limit);
            visit("Share threshold", &mut d.share_threshold);
        }
        AnalysisDraft::AcData(d) => {
            visit("Frequencies", &mut d.frequencies);
            for column in &mut d.parameter_columns {
                visit("Values", &mut column.values);
            }
        }
        AnalysisDraft::Fft(d) => {
            visit("From", &mut d.start);
            visit("To", &mut d.stop);
            visit("alfa", &mut d.alfa);
            visit("Fundamental", &mut d.fundamental);
            visit("Band from", &mut d.fmin);
            visit("Band to", &mut d.fmax);
        }
    }
}

fn ac_band(d: &mut AcSetup, visit: &mut Visit<'_>) {
    visit("Start", &mut d.fstart);
    visit("Stop", &mut d.fstop);
    visit(sweep_point_label(d.sweep), &mut d.points);
    transient_times(&mut d.at, visit);
    variable_sweep(d.over.as_mut(), visit);
}

fn frequency_band(d: &mut FrequencySweepDraft, visit: &mut Visit<'_>) {
    visit("Start", &mut d.start);
    visit("Stop", &mut d.stop);
    visit(sweep_point_label(d.sweep), &mut d.points);
}

fn transient_times(at: &mut SmallSignalAt, visit: &mut Visit<'_>) {
    if let SmallSignalAt::TransientTimes { times, .. } = at {
        visit("Times", times);
    }
}

fn variable_sweep(sweep: Option<&mut VariableSweep>, visit: &mut Visit<'_>) {
    if let Some(d) = sweep {
        visit("Start", &mut d.start);
        visit("Stop", &mut d.stop);
        visit(sweep_point_label(d.spacing), &mut d.points);
        visit("Frequency", &mut d.frequency);
    }
}

fn network_noise(d: &mut PeriodicNetworkNoiseDraft, visit: &mut Visit<'_>) {
    visit("Noise input port", &mut d.input_port);
    visit("Noise output port", &mut d.output_port);
    visit("Noise input sideband", &mut d.input_sideband);
    visit("Noise output sideband", &mut d.output_sideband);
    visit("Reference temperature (K)", &mut d.reference_temperature);
    visit(
        "Unused-channel temperature (K)",
        &mut d.termination_temperature,
    );
    visit("DSB image sideband (optional)", &mut d.image_sideband);
}

fn envelope_initialization(
    d: &mut crate::envelope_draft::EnvelopeInitializationState,
    visit: &mut Visit<'_>,
) {
    visit("Iteration limit", &mut d.max_iterations);
    visit("Relative tolerance", &mut d.reltol);
    visit("Absolute tolerance", &mut d.abstol);
    visit("Newton damping", &mut d.damping);
    visit("Stabilization periods", &mut d.pss_stabilization_periods);
    visit("Stabilization time", &mut d.pss_stabilization_time);
    visit("Points per period", &mut d.pss_points_per_period);
    visit("Minimum damping", &mut d.hb_min_damping);
    visit("Oversampling", &mut d.hb_oversample);
    visit("Collocation points", &mut d.hb_collocation_points);
    visit("GMRES restart", &mut d.hb_gmres_restart);
}

fn envelope_multirate(
    d: &mut crate::envelope_draft::EnvelopeMultirateState,
    visit: &mut Visit<'_>,
) {
    visit("Minimum slow step", &mut d.minimum_step);
    visit("Maximum slow step", &mut d.maximum_step);
    visit("Relative error tolerance", &mut d.relative_tolerance);
    visit(
        "Voltage error tolerance (V)",
        &mut d.voltage_absolute_tolerance,
    );
    visit(
        "Current error tolerance (A)",
        &mut d.current_absolute_tolerance,
    );
    visit(
        "Auxiliary error tolerance",
        &mut d.auxiliary_absolute_tolerance,
    );
    visit("Maximum rejections per step", &mut d.maximum_rejections);
    visit("Maximum accepted steps", &mut d.maximum_steps);
    visit("Harmonic orders (optional)", &mut d.harmonics);
    visit("Oversampling per carrier", &mut d.oversample);
    visit("Collocation points (optional)", &mut d.collocation_points);
    visit("Mixing order (blank: full grid)", &mut d.max_mixing_order);
    visit("Waveform default step", &mut d.source_time_step);
    visit("Newton relative tolerance", &mut d.solver_relative);
    visit("Newton current tolerance (A)", &mut d.solver_current);
    visit("Newton voltage tolerance (V)", &mut d.solver_voltage);
    visit("Newton iteration limit", &mut d.solver_iterations);
    visit("Maximum Newton backtracks", &mut d.solver_backtracks);
    visit("Krylov restart vectors", &mut d.linear_restart);
    visit("Krylov restart cycles", &mut d.linear_cycles);
    visit("Linear relative tolerance", &mut d.linear_relative);
    visit("Charge conservation (C)", &mut d.event_charge);
    visit("Flux conservation (Wb)", &mut d.event_flux);
    visit("Event current (A)", &mut d.event_current);
    visit("Event voltage (V)", &mut d.event_voltage);
    visit("Current rate (A/s)", &mut d.event_current_rate);
    visit("Voltage rate (V/s)", &mut d.event_voltage_rate);
}

/// What the form calls the point count of a DC axis in `mode`.
const fn dc_points_label(mode: usize, second: bool) -> &'static str {
    match (mode, second) {
        (3, false) => "Points per octave",
        (3, true) => "Points per octave 2",
        (_, false) => "Points per decade",
        (_, true) => "Points per decade 2",
    }
}

#[cfg(test)]
mod tests;
