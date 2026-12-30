//! SPICE PWL publication: one trace as a piecewise-linear source, written
//! to a file or kept as a stimulus's table.
//!
//! A waveform recorded in one simulation drives another: the file is a
//! subcircuit holding one independent source whose PWL breakpoints are the
//! trace's retained samples. A voltage trace becomes a voltage source and a
//! current trace a current source, between the subcircuit's two ports:
//!
//! ```text
//! .include "OUT.inc"
//! X1 in 0 PWL_OUT
//! ```
//!
//! An inline `PWL(...)` card is the form every SPICE reads, where a
//! two-column `PWL FILE=` is not. Every time and value is spelled in the
//! shortest exponent notation that reads back as the same double, which is
//! what every SPICE number parser, this product's included, reads as a plain
//! number: a source run from this file passes through the retained samples
//! exactly.
//!
//! A PWL source has one value at each time, so a trace that holds two values
//! at one instant cannot be written and is refused at that instant; a sample
//! that repeats its predecessor exactly carries nothing and is dropped.
//!
//! # Written as it is read
//!
//! The file opens with a comment stating how many breakpoints it holds and
//! the times they span, which only the last sample settles. So it is written
//! in two passes over the trace on a Results job, a block at a time: the
//! first checks every sample and counts the breakpoints, the second writes
//! them. Neither holds the trace, so a run kept in a results store exports
//! whatever its length.

use std::io::Write;
use std::sync::atomic::AtomicBool;

use super::NO_ACTIVE_ANALYSIS_MESSAGE;
use super::job::ResultExportJob;
use super::members::{ExportFile, publish_export};
use crate::product::DatasetId;
use crate::state::{AnalysisResult, AnalysisType, RetainedTrace};
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, CalculatedCurve, ResultsParts, ResultsReads, expression_outline,
    plotted_expressions,
};
use crate::workbench::workflows::export_workflow::ExportWorkflowIo;
use rspice_results::result_presentation::ExprTrace;

const LABEL: &str = "SPICE PWL";
const EXTENSION: &str = "inc";
const MIME_TYPE: &str = "text/plain;charset=utf-8";

/// The analyses whose traces are waveforms in time, which a PWL source is.
pub(super) const fn carries_time_waveforms(analysis: AnalysisType) -> bool {
    matches!(
        analysis,
        AnalysisType::Transient | AnalysisType::TransientNoise | AnalysisType::Pss
    )
}

/// The traces of `analysis` a PWL source can be written from: real samples
/// on its time axis.
pub(super) fn pwl_traces(analysis: &AnalysisResult) -> impl Iterator<Item = &RetainedTrace> {
    carries_time_waveforms(analysis.analysis_type)
        .then_some(analysis.waveforms.iter())
        .into_iter()
        .flatten()
        .filter(|waveform| takes_pwl_form(analysis, waveform))
}

/// Whether `trace` of `analysis` is a waveform in time, which a PWL source
/// is.
pub(crate) fn takes_pwl_form(analysis: &AnalysisResult, trace: &RetainedTrace) -> bool {
    carries_time_waveforms(analysis.analysis_type)
        && trace.complex.is_none()
        && matches!(
            analysis.display_unit(trace).as_deref(),
            None | Some("V" | "A")
        )
}

/// What a written source file holds.
pub(super) struct PwlFacts {
    pub subcircuit: String,
    pub source: char,
    pub points: usize,
}

/// The subcircuit name: the trace's name in the characters every SPICE
/// accepts in one. A name that had to lose characters to fit carries a digest
/// of the name it was made from, so two traces whose names read alike, `v(a)`
/// and `v_a`, never give two files one subcircuit name.
pub(super) fn subcircuit_name(trace: &str) -> String {
    let mut name = format!("PWL_{}", readable_name(trace));
    if !trace
        .chars()
        .all(|character| character.is_ascii_alphanumeric())
    {
        // FNV-1a over the exact name: stable across builds and platforms.
        let digest = trace.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
        name.push_str(&format!("_{digest:08x}"));
    }
    name
}

/// The trace's name in the characters every SPICE and every file system accept: what the
/// subcircuit is named after and the file is offered as.
fn readable_name(trace: &str) -> String {
    let mut name = String::new();
    let mut gap = false;
    for character in trace.chars() {
        if character.is_ascii_alphanumeric() {
            if gap && !name.is_empty() && !name.ends_with('_') {
                name.push('_');
            }
            name.push(character);
            gap = false;
        } else {
            gap = true;
        }
    }
    if name.is_empty() {
        name.push_str("TRACE");
    }
    name
}

/// Whether a trace of no stated unit is named as a current: `I(R1)`, or a
/// device's pin current as LTspice names one, `Ix(U1:a)`, `Ib(Q1)`.
fn named_as_current(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(['I', 'i']) else {
        return false;
    };
    rest.trim_start_matches(|character: char| character.is_ascii_alphabetic())
        .starts_with('(')
}

/// Each sample of `trace` in order, a block at a time, handed to `visit` as (time, value).
fn each_sample(
    trace: &RetainedTrace,
    mut visit: impl FnMut(f64, f64) -> Result<(), String>,
) -> Result<(), String> {
    let rows = trace.x.len();
    let read = |values, window| read_window(trace, values, window);
    let mut first = 0;
    while first < rows {
        let end = first
            .saturating_add(rspice_results::waveform::BLOCK_SAMPLES)
            .min(rows);
        let times = read(&trace.x, first..end)?;
        let values = read(&trace.y, first..end)?;
        for (&time, &value) in times.iter().zip(values.iter()) {
            visit(time, value)?;
        }
        first = end;
    }
    Ok(())
}

/// Samples `window` of `values`, a column of `trace`: borrowed from memory, or one block read
/// from its store.
fn read_window<'a>(
    trace: &RetainedTrace,
    values: &'a rspice_results::waveform::WaveformValues,
    window: std::ops::Range<usize>,
) -> Result<std::borrow::Cow<'a, [f64]>, String> {
    values
        .blocks(window)
        .next()
        .transpose()
        .map_err(|failure| format!("'{}' could not be read: {failure}", trace.name))
        .map(Option::unwrap_or_default)
}

/// The name a stimulus made of `trace` is given: the trace's name in the
/// characters every SPICE accepts in one, starting with a letter.
pub(crate) fn stimulus_name(trace: &str) -> String {
    let name = readable_name(trace);
    if name.starts_with(|character: char| character.is_ascii_alphabetic()) {
        name
    } else {
        format!("trace_{name}")
    }
}

/// Whether `trace` is a current: its unit says so, or, with no unit, its
/// name does.
fn is_current(trace: &RetainedTrace) -> bool {
    trace.unit.as_deref() == Some("A") || (trace.unit.is_none() && named_as_current(&trace.name))
}

/// `trace` as a stimulus's table, and whether it is a current: a line of
/// time and value for each breakpoint of its PWL form, in the plain numbers
/// the engine's table loader reads, every one reading back as the sample it
/// was written from.
pub(crate) fn stimulus_table(trace: &RetainedTrace) -> Result<(Vec<u8>, bool), String> {
    let mut table = Vec::new();
    each_breakpoint(trace, |time, value| {
        writeln!(table, "{time:e} {value:e}")
            .map_err(|error| format!("the table could not be written: {error}"))
    })?;
    Ok((table, is_current(trace)))
}

/// Each breakpoint of `trace`'s PWL form in order, handed to `visit` as
/// (time, value): every sample checked as a PWL source takes it, and a
/// sample that repeats its predecessor exactly dropped.
fn each_breakpoint(
    trace: &RetainedTrace,
    mut visit: impl FnMut(f64, f64) -> Result<(), String>,
) -> Result<(), String> {
    check_pwl(trace)?;
    let mut previous: Option<(f64, f64)> = None;
    each_sample(trace, |time, value| {
        if !time.is_finite() || !value.is_finite() {
            return Err(format!(
                "'{}' holds a non-finite sample at t = {time:e} s, which a PWL source cannot take.",
                trace.name
            ));
        }
        if let Some((previous_time, previous_value)) = previous {
            if time < previous_time {
                return Err(format!(
                    "'{}' steps back in time at t = {time:e} s; a PWL source needs increasing times.",
                    trace.name
                ));
            }
            if time == previous_time {
                if value.to_bits() == previous_value.to_bits() {
                    return Ok(());
                }
                return Err(format!(
                    "'{}' holds two values at t = {time:e} s ({previous_value:e} and {value:e}); a \
                     PWL source has one value at each time.",
                    trace.name
                ));
            }
        }
        previous = Some((time, value));
        visit(time, value)
    })
}

/// Whether `trace` has a PWL form, checked without reading a sample: one value at each time.
fn check_pwl(trace: &RetainedTrace) -> Result<(), String> {
    if let Some(unit) = trace.unit.as_deref()
        && !matches!(unit, "V" | "A")
    {
        return Err(format!(
            "'{}' reads in {unit}. A PWL source requires volts or amperes.",
            trace.name
        ));
    }
    if trace.x.len() != trace.y.len() {
        return Err(format!(
            "'{}' holds {} times and {} values, so it has no PWL form.",
            trace.name,
            trace.x.len(),
            trace.y.len()
        ));
    }
    if trace.x.is_empty() {
        return Err(format!("'{}' holds no samples to export.", trace.name));
    }
    Ok(())
}

/// Write `trace` of the analysis `label` as a PWL source subcircuit to `out`: every sample
/// checked and the breakpoints counted in a first pass, written in a second.
pub(super) fn write_pwl(
    label: &str,
    trace: &RetainedTrace,
    out: &mut dyn Write,
) -> Result<PwlFacts, String> {
    let current = is_current(trace);
    let source = if current { 'I' } else { 'V' };
    let unit = if current { "A" } else { "V" };
    // The first pass: what the header states, and every refusal before a byte is written.
    let mut span: Option<(f64, f64)> = None;
    let mut points = 0_usize;
    each_breakpoint(trace, |time, _| {
        span = Some(span.map_or((time, time), |(first, _)| (first, time)));
        points += 1;
        Ok(())
    })?;
    let Some((first, last)) = span else {
        return Err(format!("'{}' holds no samples to export.", trace.name));
    };
    let subcircuit = subcircuit_name(&trace.name);
    let mut out = std::io::BufWriter::with_capacity(1 << 16, out);
    let written = |error: std::io::Error| format!("the file could not be written: {error}");
    // Comment lines stay on one line each: a label is the reader's text.
    let one_line = |text: &str| text.replace(['\r', '\n'], " ");
    writeln!(
        out,
        "* SPICE PWL source: {} ({unit}) of '{}', {points} retained samples from {first:e} s to {last:e} s.",
        one_line(&trace.name),
        one_line(label),
    )
    .map_err(written)?;
    writeln!(
        out,
        "* Use: .include this file, then X<name> <p> <n> {subcircuit}"
    )
    .map_err(written)?;
    writeln!(out, ".subckt {subcircuit} p n").map_err(written)?;
    writeln!(out, "{source}1 p n PWL(").map_err(written)?;
    // The second pass: the breakpoints, a sample that repeats its predecessor dropped again.
    each_breakpoint(trace, |time, value| {
        writeln!(out, "+ {time:e} {value:e}").map_err(written)
    })?;
    writeln!(out, "+ )").map_err(written)?;
    writeln!(out, ".ends {subcircuit}").map_err(written)?;
    out.flush().map_err(written)?;
    Ok(PwlFacts {
        subcircuit,
        source,
        points,
    })
}

/// What a PWL source is written from: a signal of the analysis, or a calculated curve on its
/// plot, evaluated where it is written.
pub(super) enum PwlTrace {
    Signal(RetainedTrace),
    Calculated {
        /// The curve by name, unit and axis.
        outline: RetainedTrace,
        curve: CalculatedCurve,
    },
}

impl PwlTrace {
    fn outline(&self) -> &RetainedTrace {
        match self {
            Self::Signal(outline) | Self::Calculated { outline, .. } => outline,
        }
    }

    fn read(self, stop: &AtomicBool) -> Result<RetainedTrace, String> {
        match self {
            Self::Signal(signal) => Ok(signal),
            Self::Calculated { curve, .. } => {
                let curve = curve.evaluate(stop)?;
                check_pwl(&curve)?;
                Ok(curve)
            }
        }
    }
}

/// The calculated curves on the plot of `analysis` a PWL source can be written from, by name,
/// unit and axis.
pub(super) fn pwl_expressions<'a>(
    reads: ResultsReads<'a>,
    dataset: DatasetId,
    analysis: &'a AnalysisResult,
) -> impl Iterator<Item = (&'a ExprTrace, RetainedTrace)> {
    plotted_expressions(reads, AnalysisPresentationKey::new(dataset, analysis))
        .map(move |expression| {
            let outline = expression_outline(reads, dataset, analysis, expression);
            (expression, outline)
        })
        .filter(|(_, outline)| takes_pwl_form(analysis, outline))
}

/// The analysis and the trace a PWL source of `displayed` is written from:
/// `trace` as the form names it, else the first one on the plot. Why none
/// can be, when none can.
pub(super) fn pwl_source<'a>(
    reads: ResultsReads<'a>,
    displayed: &ResolvedResultView,
    trace: Option<&str>,
) -> Result<(&'a AnalysisResult, PwlTrace), String> {
    match displayed.primary_analysis(reads) {
        Some(analysis) if !carries_time_waveforms(analysis.analysis_type) => Err(format!(
            "A PWL source is a waveform in time, and '{}' is a {} result. Choose a transient \
             analysis.",
            analysis.label,
            analysis.analysis_type.short_label()
        )),
        Some(analysis) => {
            // The form names the trace; without it, the first one on the plot. A signal comes
            // before a calculated curve of its name.
            let signal = match trace {
                Some(name) => pwl_traces(analysis).find(|waveform| waveform.name == name),
                None => super::exported_waveforms(
                    reads,
                    displayed.dataset_id,
                    analysis,
                    super::Exported::plotted(),
                )
                .into_iter()
                .find(|waveform| takes_pwl_form(analysis, waveform)),
            };
            if let Some(signal) = signal {
                return check_pwl(signal).map(|()| (analysis, PwlTrace::Signal(signal.clone())));
            }
            let calculated = pwl_expressions(reads, displayed.dataset_id, analysis)
                .find(|(expression, _)| trace.is_none_or(|name| expression.text == name));
            match calculated {
                Some((expression, outline)) => {
                    let curve = CalculatedCurve::of(reads, analysis, expression)?;
                    Ok((analysis, PwlTrace::Calculated { outline, curve }))
                }
                None => Err(match trace {
                    Some(name) => format!("'{name}' is not a trace of '{}'.", analysis.label),
                    None => format!("No trace of '{}' is plotted to export.", analysis.label),
                }),
            }
        }
        None => Err(NO_ACTIVE_ANALYSIS_MESSAGE.to_owned()),
    }
}

pub(super) fn export_pwl(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &ResolvedResultView,
    trace: Option<&str>,
    range: super::ExportedRange,
) -> Option<ResultExportJob> {
    let reads = state.results_reads();
    let (label, waveform, range) = match pwl_source(reads, displayed, trace) {
        Ok((analysis, waveform)) => {
            let key = AnalysisPresentationKey::new(displayed.dataset_id, analysis);
            (analysis.label.clone(), waveform, range.of(reads, key))
        }
        Err(message) => {
            state.prompt_warning(message);
            return None;
        }
    };
    // Its time and value, read twice: once to check them and count the breakpoints, once to
    // write them.
    let samples = (waveform.outline().x.len() as u64).saturating_mul(4);
    publish_export(
        state,
        io,
        ExportFile {
            label: LABEL,
            title: "Export SPICE PWL Source",
            default_name: format!("{}.{EXTENSION}", readable_name(&waveform.outline().name)),
            filter_name: "SPICE PWL Source",
            extension: EXTENSION,
            mime_type: MIME_TYPE,
            text: false,
        },
        samples,
        move |out, stop| {
            let mut waveform = waveform.read(stop)?;
            if let Some(range) = range {
                super::range::keep_trace_within(&mut waveform, range)?;
            }
            let facts = write_pwl(&label, &waveform, out)?;
            Ok(format!(
                "subcircuit {} with a {} source through {} breakpoints; .include it and \
                 instance X<name> <p> <n> {}",
                facts.subcircuit,
                if facts.source == 'I' {
                    "current"
                } else {
                    "voltage"
                },
                facts.points,
                facts.subcircuit
            ))
        },
    )
}
