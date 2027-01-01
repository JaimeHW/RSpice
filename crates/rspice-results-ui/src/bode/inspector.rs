//! Inspectors for qualified frequency-response and ordinary-noise results.

use std::borrow::Cow;

use crate::presentation::frequency_readout;
use crate::printed::{PrintedTable, printed_card};
use egui::Ui;
use rspice_results::bode::AcBodeMetrics;
use rspice_results::engine_evidence::{
    QpacAnalysisResult, QpacOutput, QpxfAnalysisResult, QpxfGroupDelay, QpxfOutput,
};
use rspice_results::number_format::grouped_count;
use rspice_results::number_format::typed::FieldUnit;
use rspice_results::waveform::HeldColumn;
use rspice_ui_kit::panels::{panel_inset, section_header};
use rspice_ui_kit::plot::fmt_column_reading;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

/// The selected response and the evidence its inspector may display.
pub enum BodeInspector<'a> {
    Response(Box<BodeResponse<'a>>),
    NoResponse,
    /// The samples of the response measured are on their way from the
    /// results store.
    Reading,
    /// They could not be read, and why.
    Unread(&'a str),
    AnalysisFailed(Option<&'a str>),
    Qpac(Option<&'a QpacAnalysisResult>),
    Qpxf(Option<&'a QpxfAnalysisResult>),
    Distortion,
    /// An AC swept over the temperature or a test variable at one
    /// frequency: its points are values of that variable, not frequencies.
    SweptVariable {
        variable: &'a str,
        frequency_hz: f64,
    },
}

/// One measured frequency response.
///
/// A stability analysis's loop gain reads as the loop's margins; any other
/// response is a response, whose phase margin is no stability margin of
/// anything — a closed-loop node voltage crossing unity says nothing about
/// the loop that drives it — so it reads as gain and bandwidth instead.
pub struct BodeResponse<'a> {
    pub metrics: AcBodeMetrics,
    /// Whether the response retained a phase trace.
    pub phase_available: bool,
    /// The retained response measured, as the run names it.
    pub signal: &'a str,
    /// What the response is, which decides what the card reads of it.
    pub kind: ResponseKind,
    /// Every response of the analysis the card can measure, the measured one
    /// among them. With two or more the card offers the choice.
    pub candidates: &'a [String],
    /// Every member's response, when the analysis is one of a family, a
    /// row each.
    pub family: Family<'a>,
}

/// The family a measured response is one of.
#[derive(Debug, Clone, Copy)]
pub enum Family<'a> {
    /// The analysis stands on its own.
    None,
    /// The samples of some of its members are still being read.
    Reading,
    Read(MemberFamily<'a>),
}

/// What a measured response is, which decides what its card reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResponseKind {
    /// A circuit's response at the frequency it is driven at, an `.AC` or a
    /// `.TF`: its gain at the bottom of the sweep, its bandwidth and where
    /// it crosses unity.
    Response,
    /// A stability analysis's loop gain, which alone has margins.
    LoopGain,
    /// A periodic small-signal transfer swept over the offset from its
    /// carrier: a conversion from one sideband to another. Its first offset
    /// is no DC, and it has no amplifier's pole and no loop, so it reads as
    /// its gain at the first offset, its peak, and where it falls 3 dB from
    /// the first offset's gain.
    Conversion(Conversion),
}

/// What a conversion's card reads besides the figures every response has.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Conversion {
    /// The first offset the sweep holds, where its first gain is read.
    pub first_offset_hz: Option<f64>,
    /// The greatest gain over the sweep in dB, and the first offset it is
    /// reached at.
    pub peak: Option<(f64, f64)>,
}

impl Conversion {
    /// Read off a conversion's offsets and its gain in dB at each. A sample
    /// that is not finite is never its peak, and of equal gains the lowest
    /// offset is.
    pub fn of(offsets: &[f64], gain_db: &[f64]) -> Self {
        let peak = offsets
            .iter()
            .zip(gain_db)
            .filter(|(offset, gain)| offset.is_finite() && gain.is_finite())
            .fold(
                None,
                |held: Option<(f64, f64)>, (&offset, &gain)| match held {
                    Some((best, _)) if best >= gain => held,
                    _ => Some((gain, offset)),
                },
            );
        Self {
            first_offset_hz: offsets.first().copied().filter(|offset| offset.is_finite()),
            peak,
        }
    }
}

/// A family's members as the card's table reads them.
#[derive(Debug, Clone, Copy)]
pub struct MemberFamily<'a> {
    /// The quantities the members step, `temp, rload`, which head their
    /// column where they fit it; none when no quantities name every member.
    pub quantities: Option<&'a str>,
    /// What one member is called, `Point`, which heads the column where the
    /// quantities do not fit it or there are none.
    pub noun: &'a str,
    /// Each member's figures, in family order.
    pub members: &'a [MemberResponse],
    /// Why a member's samples could not be read, when it has no row for it.
    pub unread: Option<&'a str>,
}

/// One member of a family's responses, as the card's table reads it.
#[derive(Debug, Clone)]
pub struct MemberResponse {
    /// The member's value in the quantity its family steps, `1n`, or its
    /// label when no one quantity names it.
    pub name: String,
    pub metrics: AcBodeMetrics,
    /// The member's greatest gain over its sweep in dB, for a conversion;
    /// none for any other response.
    pub peak_db: Option<f64>,
}

/// Summary facts of the selected retained ordinary-noise spectrum for the
/// right panel's card. The spectrum itself renders through the waves
/// pane-stack's nV/√Hz projection.
pub struct NoiseSpectrumModel {
    pub frequency: HeldColumn,
    pub total_rms: Option<f64>,
    /// What the output-referred density integrates to: `V rms`, or `A rms`
    /// for a current.
    pub total_rms_unit: &'static str,
    /// Why there is no output figure, when there is none.
    pub total_absent: Option<&'static str>,
    pub input_rms: Option<f64>,
    pub input_rms_unit: &'static str,
    /// Why there is no input-referred figure, when there is none.
    pub input_absent: Option<&'static str>,
    /// The band the figures integrate over, as a range field spells it:
    /// `1 Hz … 10 MHz`.
    pub band: String,
    /// The frequencies the run's densities reach, lowest then highest.
    pub sweep: (f64, f64),
    /// The band and the frequency the reader reads the noise at.
    pub asked: NoiseSpan,
    /// The densities at the reader's frequency: its spelling, the output's and
    /// the input's, each `None` where there is none, and their units.
    pub spot: Option<SpotNoise>,
    /// An edge's jitter, for a periodic noise run sampled at an edge's
    /// timing: its density is the edge's timing in s²/Hz, not a voltage.
    pub jitter: Option<EdgeJitter>,
}

/// What part of the sweep the reader reads the noise over: a band, the whole
/// sweep when `None`, and a frequency when one is given.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NoiseSpan {
    pub band: Option<(f64, f64)>,
    pub spot: Option<f64>,
}

/// The noise densities at one frequency.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotNoise {
    /// The frequency as a readout spells it, `1 kHz`.
    pub at: String,
    /// In `V/√Hz`, or in the unit beside it.
    pub output: Option<f64>,
    pub output_unit: String,
    pub input: Option<f64>,
    pub input_unit: String,
}

/// An edge's jitter from its timing density over the band: the rms of the
/// edge's deviation, and Jc and Jcc where the sweep reaches half the carrier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeJitter {
    pub rms_s: Option<f64>,
    pub cycle: Option<rspice_results::phase_noise::CycleJitter>,
}

/// Render the inspector for the response qualified by the host document,
/// its readouts at the reader's `significant_digits`. Returns the index in
/// [`BodeResponse::candidates`] of a response the reader chose to measure
/// instead.
pub fn right_panel(
    ui: &mut Ui,
    model: BodeInspector<'_>,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Option<usize> {
    match model {
        // A section is drawn only with rows to list: an analysis that kept
        // no QPXF or QPAC record (one read back without it) has none.
        BodeInspector::Qpxf(response) => {
            if let Some(response) = response {
                section_header(ui, "QPXF unit transfers", None);
                let m = &response.metadata;
                let mut rows = vec![
                    (
                        "Output",
                        format!(
                            "{} at {}",
                            qpxf_output_label(&m.request.output),
                            tuple_label(&m.request.output_lattice)
                        ),
                        true,
                    ),
                    (
                        "Tones",
                        frequency_list(&m.grid.frequencies_hz, quantity_policy, significant_digits),
                        false,
                    ),
                    (
                        "Sources",
                        m.input_sources
                            .iter()
                            .map(|source| source.name.clone())
                            .collect::<Vec<_>>()
                            .join(", "),
                        false,
                    ),
                ];
                if m.request.group_delay {
                    let undefined = response
                        .transfers
                        .iter()
                        .filter_map(|t| t.group_delay.as_ref())
                        .flatten()
                        .filter(|d| !matches!(d, QpxfGroupDelay::Finite(_)))
                        .count();
                    if undefined > 0 {
                        rows.push((
                            "Group delay",
                            format!("{} points undefined", grouped_count(undefined)),
                            false,
                        ));
                    }
                }
                crate::presentation::stat_table(ui, &rows);
            }
            None
        }
        BodeInspector::Qpac(response) => {
            if let Some(response) = response {
                section_header(ui, "QPAC conversion response", None);
                let m = &response.metadata;
                let rows = [
                    ("Source", m.request.input_source.clone(), true),
                    (
                        "Sideband in → out",
                        format!(
                            "{} → {}",
                            tuple_label(&m.request.input_lattice),
                            match &m.request.output {
                                QpacOutput::Named { lattice, .. } => tuple_label(lattice),
                                QpacOutput::EverySideband { .. } =>
                                    format!("{} sideband tuples", m.sideband_tuples().len()),
                            }
                        ),
                        false,
                    ),
                    (
                        "Tones",
                        frequency_list(&m.tone_frequencies_hz, quantity_policy, significant_digits),
                        false,
                    ),
                ];
                crate::presentation::stat_table(ui, &rows);
            }
            None
        }
        // The distortion sheet's whole panel was one implementation sentence.
        BodeInspector::Distortion => None,
        BodeInspector::Response(response) => {
            response_card(ui, *response, quantity_policy, significant_digits)
        }
        BodeInspector::NoResponse => {
            section_header(ui, "Response", None);
            crate::presentation::panel_note(ui, "No AC response in this run.");
            None
        }
        BodeInspector::Reading => {
            section_header(ui, "Response", None);
            crate::presentation::panel_note(
                ui,
                "The samples of this response are still being read.",
            );
            None
        }
        BodeInspector::Unread(reason) => {
            section_header(ui, "Response", None);
            crate::presentation::panel_note(
                ui,
                &format!("This response could not be read: {reason}."),
            );
            None
        }
        // A bandwidth and a margin are read across frequency, which this
        // sweep holds still.
        BodeInspector::SweptVariable {
            variable,
            frequency_hz,
        } => {
            section_header(ui, "Response", None);
            let point = if variable.eq_ignore_ascii_case("TEMP") {
                "one temperature".to_owned()
            } else {
                format!("one value of {variable}")
            };
            crate::presentation::panel_note(
                ui,
                &format!(
                    "Each point is the response at {point}, all at {}, so there is no \
                     bandwidth or margin to read.",
                    fmt_column_reading(frequency_hz, "Hz", 4)
                ),
            );
            None
        }
        BodeInspector::AnalysisFailed(reason) => {
            section_header(ui, "Response", None);
            crate::presentation::panel_note(
                ui,
                &match reason {
                    Some(reason) => format!(
                        "The selected frequency response did not converge, so no margins are reported: {reason}"
                    ),
                    None => "The selected frequency response did not converge, so no margins are reported.".to_owned(),
                },
            );
            None
        }
    }
}

/// The card of one measured response: the loop's margins for a loop gain,
/// gain and bandwidth for anything else, under the response it measures.
fn response_card(
    ui: &mut Ui,
    response: BodeResponse<'_>,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Option<usize> {
    let BodeResponse {
        metrics,
        phase_available,
        signal,
        kind,
        candidates,
        family,
    } = response;
    let loop_gain = kind == ResponseKind::LoopGain;
    section_header(ui, if loop_gain { "Stability" } else { "Response" }, None);
    let measured = if loop_gain { "Loop gain" } else { "Response" };
    let picked = (candidates.len() > 1)
        .then(|| measured_chooser(ui, measured, signal, candidates))
        .flatten();
    let mut rows = card_rows(signal, metrics, kind, quantity_policy, significant_digits);
    // The chooser above names the response already.
    if candidates.len() > 1 {
        rows.remove(0);
    }
    // A family's figures are a row per member under the response they
    // measure, not the first member's alone.
    let family = match family {
        Family::Read(family) if loop_gain || family.members.len() < 2 => Family::None,
        family => family,
    };
    if !matches!(family, Family::None) {
        rows.truncate(usize::from(candidates.len() <= 1));
    }
    let shown: Vec<(&str, String, bool)> = rows
        .iter()
        .map(|(label, value, strong)| (label.as_ref(), value.clone(), *strong))
        .collect();
    crate::presentation::stat_table(ui, &shown);
    match family {
        Family::None => {}
        Family::Reading => {
            crate::presentation::panel_note(ui, "The samples of the family are still being read.")
        }
        Family::Read(family) => {
            member_table(ui, family, kind, quantity_policy, significant_digits);
            if let Some(reason) = family.unread {
                crate::presentation::panel_note(
                    ui,
                    &format!(
                        "Members are missing, because their samples could not be read: {reason}."
                    ),
                );
            }
        }
    }

    match kind {
        // A conversion has no loop to take margins from and no pole to
        // sweep below: neither note says anything of it.
        ResponseKind::Conversion(_) => return picked,
        ResponseKind::Response => {
            crate::presentation::panel_note(
                ui,
                "Stability margins are read from a loop gain: run a stability (.STB) analysis.",
            );
            if starts_above_dc(&metrics) {
                crate::presentation::panel_note(ui, START_LOWER_FOR_DC);
            }
            return picked;
        }
        ResponseKind::LoopGain => {}
    }

    // A folded phase margin reads like a verdict and is not one. It goes above
    // the sweep-provenance notes because it is the stronger claim: the others
    // qualify what the number is referenced to, this one says the number alone
    // cannot settle the question it looks like it answers.
    if let Some(loop_phase) = metrics.pm_phase_deg
        && rspice_results::stability::phase_margin_is_folded(loop_phase)
    {
        crate::presentation::panel_note(
            ui,
            &rspice_results::stability::folded_phase_margin_note(loop_phase),
        );
    }

    if !phase_available {
        crate::presentation::panel_note(
            ui,
            "The run kept this loop gain without its phase, so its margins cannot be read. Run \
             the analysis again to keep both.",
        );
    } else if starts_above_dc(&metrics) {
        crate::presentation::panel_note(ui, START_LOWER_FOR_DC);
    }
    picked
}

/// What a card says under a gain that [`starts_above_dc`].
const START_LOWER_FOR_DC: &str = "A(f_min) is the gain at the lowest frequency of the sweep, which may not be the gain at DC. \
     Start the sweep at a lower frequency to read that one.";

/// Whether the card's first gain is one a sweep from a lower frequency would
/// read at DC instead. A signal that is 0 has no gain at any frequency.
fn starts_above_dc(metrics: &AcBodeMetrics) -> bool {
    !metrics.adc_is_dc && metrics.adc_db.is_some_and(f64::is_finite)
}

/// A family's response figures, one row per member: its value in the
/// quantities the family steps, its gain at the bottom of the sweep, and the
/// frequencies its gain falls 3 dB at and crosses unity at, each reading
/// with its unit muted, under one head row; a conversion's members read
/// their gain at the first offset, their peak gain and where they fall 3 dB
/// from the first offset's gain. A frequency the sweep never reaches reads
/// as a faint dash that says so on hover. The member column takes the
/// width the figures leave, so the table fills the panel at every width. It
/// is headed by the quantities where they fit it, sorted or not, and by what
/// one member is called where they do not, the quantities then shown on
/// hover; its names give up width before any figure does, then shown whole
/// on hover.
fn member_table(
    ui: &mut Ui,
    family: MemberFamily<'_>,
    kind: ResponseKind,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) {
    use rspice_ui_kit::widgets::table::{
        CELL_PAD, Cell, Column, DataTable, SortKey, TABLE_EDGE_INSET, TextRun,
        fitted_standard_width,
    };
    let MemberFamily {
        quantities,
        noun,
        members,
        ..
    } = family;
    // `4.121 kHz`: the figure in primary text, its unit muted.
    let reading = |words: String, sort: f64| {
        let runs = match words.rsplit_once(' ') {
            Some((number, unit)) => vec![
                TextRun::Value(number.to_owned()),
                TextRun::Muted(format!(" {unit}")),
            ],
            None => vec![TextRun::Value(words)],
        };
        Cell::runs(runs).sort_by(SortKey::Number(sort))
    };
    let conversion = matches!(kind, ResponseKind::Conversion(_));
    let adc_is_dc = members.iter().all(|member| member.metrics.adc_is_dc);
    let (low, bandwidth) = low_frequency_labels(adc_is_dc);
    // Each figure column's head and what its hover spells out.
    let heads: [(&str, Option<&str>); 3] = if conversion {
        [
            ("Gain", Some("Gain at the first offset")),
            ("Peak", Some("Peak gain")),
            ("\u{2212}3 dB", Some(FALLS_FROM_FIRST_OFFSET)),
        ]
    } else {
        [
            (low, None),
            ("\u{2212}3 dB", Some(bandwidth)),
            ("Unity", Some("Unity-gain frequency")),
        ]
    };
    let frequency = |value: Option<f64>| match value {
        Some(hertz) => reading(
            frequency_readout(quantity_policy, hertz, significant_digits),
            hertz,
        ),
        None => Cell::faint("\u{2014}")
            .hint(NOT_REACHED)
            .sort_by(SortKey::Number(f64::INFINITY)),
    };
    let gain = |decibels: Option<f64>| match decibels {
        Some(decibels) => reading(
            fmt_column_reading(decibels, "dB", significant_digits),
            decibels,
        ),
        None => Cell::faint("\u{2014}").sort_by(SortKey::Number(f64::NEG_INFINITY)),
    };
    let rows: Vec<Vec<Cell>> = members
        .iter()
        .enumerate()
        .map(|(index, member)| {
            let m = member.metrics;
            let name = Cell::text(member.name.clone()).sort_by(SortKey::Number(index as f64));
            if conversion {
                vec![
                    name,
                    gain(m.adc_db),
                    gain(member.peak_db),
                    frequency(m.f3db),
                ]
            } else {
                vec![
                    name,
                    gain(m.adc_db),
                    frequency(m.f3db),
                    frequency(m.unity_gain),
                ]
            }
        })
        .collect();
    let fitted = |column: usize, head: &str| {
        fitted_standard_width(ui, head, rows.iter().filter_map(|cells| cells.get(column)))
    };
    // The first column's words start on the panel inset, not a cell's pad,
    // and the last column's end on it.
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    let figures = [
        fitted(1, heads[0].0),
        fitted(2, heads[1].0),
        fitted(3, heads[2].0) + edge,
    ];
    // The table runs out to the panel's edges, past the body's inset; the
    // member column takes what the figures leave.
    let across = rspice_ui_kit::panels::panel_bleed(ui, ui.available_rect_before_wrap());
    let room = (across.width() - figures.iter().sum::<f32>()).max(0.0);
    let head = quantities
        .filter(|quantities| {
            fitted_standard_width(ui, quantities, std::iter::empty()) + edge <= room
        })
        .unwrap_or(noun);
    let mut member = Column::name(head, (fitted(0, head) + edge).min(room));
    if let Some(quantities) = quantities.filter(|quantities| *quantities != head) {
        member = member.tooltip(quantities);
    }
    let figure = |(head, hover): (&str, Option<&str>), width: f32| {
        let column = Column::number(head, width);
        match hover {
            Some(hover) => column.tooltip(hover),
            None => column,
        }
    };
    let columns = [
        member,
        figure(heads[0], figures[0]),
        figure(heads[1], figures[1]),
        figure(heads[2], figures[2]),
    ];
    crate::presentation::with_table_state(ui, "bode-family", |ui, state| {
        DataTable::new("rspice.results.bode.family", &columns, rows.len())
            .state(state)
            .standard_rows()
            .show(ui, |index| rows[index].clone())
    });
}

/// The choice of which response the card measures: a label, then a select
/// the panel's width. Returns the index of a response the reader picked.
fn measured_chooser(
    ui: &mut Ui,
    label: &str,
    signal: &str,
    candidates: &[String],
) -> Option<usize> {
    let inset = panel_inset(ui);
    let dim = Tokens::get(ui.ctx()).color.text_dim;
    ui.horizontal(|ui| {
        ui.add_space(inset);
        ui.label(
            egui::RichText::new(label)
                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                .color(dim),
        );
    });
    let picked = ui
        .horizontal(|ui| {
            ui.add_space(inset);
            let width = (ui.available_width() - inset).max(80.0);
            rspice_ui_kit::widgets::select(
                ui,
                "rspice.results.bode.measured",
                label,
                signal,
                candidates,
                width,
            )
        })
        .inner;
    ui.add_space(5.0);
    picked.filter(|index| candidates.get(*index).is_some_and(|name| name != signal))
}

/// A signed tone tuple as the reader writes it: `(1, −1)`.
fn tuple_label(tuple: &[i32]) -> String {
    format!(
        "({})",
        tuple
            .iter()
            .map(|k| if *k < 0 {
                format!("−{}", k.unsigned_abs())
            } else {
                k.to_string()
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// A QPXF output as a signal accessor, never the Rust enum behind it.
fn qpxf_output_label(output: &QpxfOutput) -> String {
    match output {
        QpxfOutput::Voltage { positive, negative } => {
            if negative.is_empty() || negative == "0" {
                format!("V({positive})")
            } else {
                format!("V({positive},{negative})")
            }
        }
        QpxfOutput::BranchCurrent { branch } => format!("I({branch})"),
    }
}

/// A tone list in the reader's frequency units.
fn frequency_list(
    frequencies: &[f64],
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> String {
    frequencies
        .iter()
        .map(|frequency| frequency_readout(quantity_policy, *frequency, significant_digits))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How the lowest swept frequency's gain is labelled.
///
/// The label is a claim about the sweep, not decoration: `gain_db.first()`
/// is the gain at `f_min`, and calling it `A_dc` on a sweep opened above the
/// dominant pole reports mid-rolloff gain as DC gain — and puts the −3 dB
/// point 3 dB below a figure that was never the DC gain either. So the
/// label says which quantity it is, and the bandwidth names the same
/// reference.
fn low_frequency_labels(adc_is_dc: bool) -> (&'static str, &'static str) {
    if adc_is_dc {
        ("A_dc", "\u{2212}3 dB bandwidth")
    } else {
        ("A(f_min)", "\u{2212}3 dB re A(f_min)")
    }
}

/// A row's value, or a dash for a figure the sweep holds nothing to read
/// from.
fn or_dash(value: Option<String>) -> String {
    value.unwrap_or_else(|| "\u{2014}".to_owned())
}

/// A frequency the response crosses at, or that it does not cross within
/// the sweep.
const NOT_REACHED: &str = "Not reached";

/// What a figure the card cannot read reads in its row; a note under the
/// table says why.
const NOT_AVAILABLE: &str = "Not available";

/// Where a conversion's gain falls 3 dB below its gain at the first offset:
/// the reference it is measured from, which is no peak and no DC.
const FALLS_FROM_FIRST_OFFSET: &str = "\u{2212}3 dB re first offset";

/// One row of a card: its label, its reading, and whether the reading is
/// one of the card's headline figures.
type Row = (Cow<'static, str>, String, bool);

/// The card's rows for a response of `kind`, the response measured first.
fn card_rows(
    signal: &str,
    metrics: AcBodeMetrics,
    kind: ResponseKind,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Vec<Row> {
    match kind {
        ResponseKind::Response => {
            response_rows(signal, metrics, quantity_policy, significant_digits)
        }
        ResponseKind::LoopGain => {
            stability_rows(signal, metrics, quantity_policy, significant_digits)
        }
        ResponseKind::Conversion(conversion) => conversion_rows(
            signal,
            metrics,
            conversion,
            quantity_policy,
            significant_digits,
        ),
    }
}

/// The stability card's rows: the loop gain measured, then each margin and
/// the frequency it was found at, as the Nyquist panel prints them, then the
/// loop's gain at the bottom of the sweep.
fn stability_rows(
    signal: &str,
    m: AcBodeMetrics,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Vec<Row> {
    let (low, _) = low_frequency_labels(m.adc_is_dc);
    let margin = |value: Option<f64>, hertz: Option<f64>| {
        value
            .zip(hertz)
            .map(|(value, hertz)| super::margins::Margin { value, hertz })
    };
    let mut rows = vec![("Loop gain".into(), signal.to_owned(), false)];
    rows.extend(
        super::margins::rows(
            margin(m.pm_deg, m.ugf),
            margin(m.gm_db, m.f180),
            quantity_policy,
            significant_digits,
        )
        .map(|(label, value, strong)| (label.into(), value, strong)),
    );
    rows.push((
        low.into(),
        or_dash(
            m.adc_db
                .map(|decibels| fmt_column_reading(decibels, "dB", significant_digits)),
        ),
        false,
    ));
    rows
}

/// The response card's rows: the response measured, its gain at the bottom
/// of the sweep, its bandwidth, and where its gain crosses unity.
fn response_rows(
    signal: &str,
    m: AcBodeMetrics,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Vec<Row> {
    let (low, bandwidth) = low_frequency_labels(m.adc_is_dc);
    let frequency = |value: Option<f64>| {
        value.map_or_else(
            || NOT_REACHED.to_owned(),
            |hertz| frequency_readout(quantity_policy, hertz, significant_digits),
        )
    };
    vec![
        ("Response".into(), signal.to_owned(), false),
        (
            low.into(),
            or_dash(
                m.adc_db
                    .map(|decibels| fmt_column_reading(decibels, "dB", significant_digits)),
            ),
            true,
        ),
        (bandwidth.into(), frequency(m.f3db), true),
        ("Unity-gain freq".into(), frequency(m.unity_gain), false),
    ]
}

/// A conversion card's rows: the response measured, its gain at the first
/// offset, named by that offset since it is no DC, its peak gain and the
/// offset it peaks at, and where its gain falls 3 dB from the first
/// offset's. A conversion crosses no unity gain worth reading.
fn conversion_rows(
    signal: &str,
    m: AcBodeMetrics,
    conversion: Conversion,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Vec<Row> {
    let frequency = |hertz: f64| frequency_readout(quantity_policy, hertz, significant_digits);
    let gain = |decibels: Option<f64>| {
        or_dash(decibels.map(|decibels| fmt_column_reading(decibels, "dB", significant_digits)))
    };
    let first = conversion
        .first_offset_hz
        .map_or(Cow::Borrowed("Gain at first offset"), |hertz| {
            Cow::Owned(format!("Gain at {}", frequency(hertz)))
        });
    vec![
        ("Response".into(), signal.to_owned(), false),
        (first, gain(m.adc_db), true),
        (
            "Peak gain".into(),
            gain(conversion.peak.map(|(decibels, _)| decibels)),
            true,
        ),
        (
            "Peak offset".into(),
            or_dash(conversion.peak.map(|(_, hertz)| frequency(hertz))),
            false,
        ),
        (
            FALLS_FROM_FIRST_OFFSET.into(),
            m.f3db.map_or_else(|| NOT_REACHED.to_owned(), frequency),
            true,
        ),
    ]
}

/// The figures the response card shows, worded and formatted as it shows
/// them, without the line naming the response: what a printed figure of
/// the response carries under its plot, where its key names the response.
pub fn card_figures(
    signal: &str,
    metrics: AcBodeMetrics,
    kind: ResponseKind,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) -> Vec<(String, String)> {
    card_rows(signal, metrics, kind, quantity_policy, significant_digits)
        .into_iter()
        .skip(1)
        .map(|(label, value, _)| (label.into_owned(), value))
        .collect()
}

/// Render the summary of the selected, validated ordinary-noise spectrum,
/// its readouts at the reader's `significant_digits`, under the band and the
/// frequency it is read at. What the reader set those to, when they did.
pub fn noise_spectrum_right_panel(
    ui: &mut Ui,
    model: Option<&NoiseSpectrumModel>,
    quantities: QuantityPresentationPolicy,
    significant_digits: usize,
) -> Option<NoiseSpan> {
    section_header(ui, "Noise spectrum", None);
    let Some(model) = model else {
        crate::presentation::panel_note(ui, "No noise spectrum in this run.");
        return None;
    };
    let mut asked = None;
    rspice_ui_kit::panels::panel_body(ui, |ui| asked = span_rows(ui, model, quantities));
    let mut rows = noise_spectrum_rows(model, significant_digits);
    // The fields above say where the noise is read.
    rows.retain(|(name, _, _)| !matches!(*name, BAND_ROW | SPOT_ROW));
    crate::presentation::stat_table(ui, &rows);
    let output_absent = model.total_absent.filter(|_| model.jitter.is_none());
    for why in output_absent.into_iter().chain(model.input_absent) {
        crate::presentation::panel_note(ui, why);
    }
    asked
}

/// The fields for the band the noise is integrated over and the frequency it
/// is read at. What they were set to, when the reader changed one.
fn span_rows(
    ui: &mut Ui,
    model: &NoiseSpectrumModel,
    quantities: QuantityPresentationPolicy,
) -> Option<NoiseSpan> {
    use crate::phase_noise::band_with_edge;
    use crate::quantity_field::quantity_row;
    const SHEET: &str = "rspice.results.noise-band";
    let unit = FieldUnit::shown("Hz", quantities);
    let (asked, sweep) = (model.asked, model.sweep);
    let band = asked.band.unwrap_or(sweep);
    let mut changed = None;
    for (label, edge, low_edge) in [("From", band.0, true), ("To", band.1, false)] {
        let with = |typed| band_with_edge(typed, low_edge, band, sweep, &unit);
        let means = if low_edge {
            "start of the sweep"
        } else {
            "end of the sweep"
        };
        let entered = quantity_row(ui, SHEET, label, Some(edge), &unit, Some(means), |typed| {
            with(typed).map(|_| ())
        });
        if let Some(Ok(typed)) = entered.map(with) {
            changed = Some(NoiseSpan {
                band: Some(typed).filter(|band| *band != sweep),
                ..asked
            });
        }
    }
    let inside = |typed: Option<f64>| match typed {
        Some(hertz) if hertz < sweep.0 || hertz > sweep.1 => Err(format!(
            "The frequency has to lie in the sweep, {} to {}.",
            unit.print(sweep.0),
            unit.print(sweep.1)
        )),
        _ => Ok(()),
    };
    let none = Some("none");
    let entered = quantity_row(ui, SHEET, SPOT_ROW, asked.spot, &unit, none, inside);
    if let Some(spot) = entered {
        changed = Some(NoiseSpan { spot, ..asked });
    }
    changed
}

/// The noise card in its words, for a printed page: the band and the totals
/// over it, each in its own unit.
pub fn printed_noise_spectrum(
    model: &NoiseSpectrumModel,
    significant_digits: usize,
) -> (String, PrintedTable) {
    let rows = noise_spectrum_rows(model, significant_digits);
    (
        "Noise spectrum".to_owned(),
        printed_card(rows.into_iter().map(|(name, reading, _)| (name, reading))),
    )
}

/// The noise card's rows that say where the noise is read.
const BAND_ROW: &str = "Band";
const SPOT_ROW: &str = "Spot frequency";

/// The noise card's rows: the band, the output's total or jitter over it and
/// the total referred to the input, then the densities at the reader's
/// frequency.
fn noise_spectrum_rows(
    model: &NoiseSpectrumModel,
    significant_digits: usize,
) -> Vec<(&'static str, String, bool)> {
    let figure = |value: Option<f64>, unit: &str| {
        (
            value.map_or_else(
                || NOT_AVAILABLE.to_owned(),
                |value| fmt_column_reading(value, unit, significant_digits),
            ),
            value.is_some(),
        )
    };
    let mut rows = vec![(BAND_ROW, model.band.clone(), false)];
    match model.jitter {
        Some(jitter) => {
            let (text, strong) = figure(jitter.rms_s, "s rms");
            rows.push(("Jitter", text, strong));
            if let Some(cycle) = jitter.cycle {
                let (text, _) = figure(Some(cycle.cycle_s), "s rms");
                rows.push(("Jc", text, false));
                let (text, _) = figure(Some(cycle.cycle_to_cycle_s), "s rms");
                rows.push(("Jcc", text, false));
            }
        }
        None => {
            let (text, strong) = figure(model.total_rms, model.total_rms_unit);
            rows.push(("Output integrated", text, strong));
        }
    }
    let (text, strong) = figure(model.input_rms, model.input_rms_unit);
    rows.push(("Input referred", text, strong));
    if let Some(spot) = &model.spot {
        rows.push((SPOT_ROW, spot.at.clone(), false));
        let (text, strong) = figure(spot.output, &spot.output_unit);
        rows.push(("Spot output", text, strong));
        let (text, strong) = figure(spot.input, &spot.input_unit);
        rows.push(("Spot input", text, strong));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sweep that opens above the dominant pole has no DC gain in it. The
    /// card must not label mid-rolloff gain `A_dc`, and the bandwidth has to
    /// name the reference it was actually measured from.
    #[test]
    fn the_low_frequency_gain_is_labelled_by_what_the_sweep_proves() {
        let margins = AcBodeMetrics {
            adc_db: Some(20.0),
            adc_is_dc: false,
            ugf: Some(1.0e4),
            f3db: Some(1.0e2),
            ..Default::default()
        };
        let policy = QuantityPresentationPolicy::default();

        let labels = |adc_is_dc| {
            response_rows(
                "V(out)",
                AcBodeMetrics {
                    adc_is_dc,
                    ..margins
                },
                &policy,
                4,
            )
            .into_iter()
            .map(|(label, _, _)| label)
            .collect::<Vec<_>>()
        };

        assert_eq!(labels(true)[1..3], ["A_dc", "\u{2212}3 dB bandwidth"]);
        assert_eq!(
            labels(false)[1..3],
            ["A(f_min)", "\u{2212}3 dB re A(f_min)"]
        );
    }

    /// Only a loop gain has stability margins: a response card states gain
    /// and bandwidth and no margin, and each card names what it measured.
    #[test]
    fn only_a_loop_gain_reads_as_margins_and_each_card_names_its_response() {
        let metrics = AcBodeMetrics {
            adc_db: Some(12.04),
            adc_is_dc: true,
            ugf: Some(1_232.8),
            unity_gain: Some(1_232.8),
            pm_deg: Some(27.144_6),
            pm_phase_deg: Some(-152.855_4),
            f180: Some(1_732.05),
            gm_db: Some(6.020_6),
            f3db: Some(510.0),
            ..Default::default()
        };
        let policy = QuantityPresentationPolicy::default();

        let response = response_rows("V(out)", metrics, &policy, 4);
        let rows = response
            .iter()
            .map(|(label, value, _)| (label.as_ref(), value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                ("Response", "V(out)"),
                ("A_dc", "12.04 dB"),
                ("\u{2212}3 dB bandwidth", "510.0 Hz"),
                ("Unity-gain freq", "1.233 kHz"),
            ]
        );
        assert!(
            response
                .iter()
                .all(|(label, _, _)| !label.contains("margin")),
            "{response:?}"
        );

        let stability = stability_rows("Loop Gain", metrics, &policy, 4);
        let rows = stability
            .iter()
            .map(|(label, value, _)| (label.as_ref(), value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                ("Loop gain", "Loop Gain"),
                ("Phase margin", "27.14\u{b0}"),
                ("Gain crossover", "1.233 kHz"),
                ("Gain margin", "6.02 dB"),
                ("Phase crossover", "1.732 kHz"),
                ("A_dc", "12.04 dB"),
            ]
        );
    }

    /// A periodic transfer reads as a conversion: its gain at the first
    /// offset, named by that offset, its peak and the offset it peaks at,
    /// and where it falls 3 dB from the first offset's gain. However flat
    /// its first decade, its first gain is never called DC, and it shows no
    /// unity-gain crossing.
    #[test]
    fn a_periodic_transfer_reads_as_a_conversion() {
        let metrics = AcBodeMetrics {
            adc_db: Some(-12.04),
            adc_is_dc: true,
            ugf: Some(5.0e5),
            f3db: Some(2.5e5),
            ..Default::default()
        };
        let conversion = Conversion {
            first_offset_hz: Some(1.0e3),
            peak: Some((-9.5, 4.0e4)),
        };
        let policy = QuantityPresentationPolicy::default();
        let rows = card_rows(
            "V(OUT)[sb=+1]",
            metrics,
            ResponseKind::Conversion(conversion),
            &policy,
            4,
        );
        let rows = rows
            .iter()
            .map(|(label, value, _)| (label.as_ref(), value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                ("Response", "V(OUT)[sb=+1]"),
                ("Gain at 1.000 kHz", "\u{2212}12.04 dB"),
                ("Peak gain", "\u{2212}9.50 dB"),
                ("Peak offset", "40.00 kHz"),
                ("\u{2212}3 dB re first offset", "250.0 kHz"),
            ]
        );
    }

    /// A conversion peaks at its greatest finite gain, at the lowest offset
    /// that reaches it; one with no finite gain has no peak.
    #[test]
    fn a_conversion_peaks_at_its_greatest_finite_gain() {
        assert_eq!(
            Conversion::of(&[10.0, 100.0, 1.0e3, 1.0e4], &[-20.0, f64::NAN, -6.0, -6.0]),
            Conversion {
                first_offset_hz: Some(10.0),
                peak: Some((-6.0, 1.0e3)),
            }
        );
        assert_eq!(
            Conversion::of(&[10.0, 100.0], &[f64::NEG_INFINITY; 2]),
            Conversion {
                first_offset_hz: Some(10.0),
                peak: None,
            }
        );
    }

    /// Every text the card of a response of `kind` paints.
    fn painted_card(metrics: AcBodeMetrics, kind: ResponseKind) -> Vec<String> {
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let policy = QuantityPresentationPolicy::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(312.0, 900.0),
            )),
            ..Default::default()
        };
        let (output, _) = rspice_ui_kit::probe::pass(&ctx, input, |ui: &mut Ui| {
            rspice_ui_kit::panels::panel_body(ui, |ui| {
                right_panel(
                    ui,
                    BodeInspector::Response(Box::new(BodeResponse {
                        metrics,
                        phase_available: true,
                        signal: "V(out)",
                        kind,
                        candidates: &[],
                        family: Family::None,
                    })),
                    &policy,
                    4,
                );
            });
        });
        painted_text(&output)
            .into_iter()
            .map(|(text, _, _, _)| text)
            .collect()
    }

    /// Only a response at the frequency the circuit is driven at is told
    /// that margins are read from a loop gain and that its sweep opened
    /// above its pole; a conversion is told neither and shows no unity-gain
    /// crossing.
    #[test]
    fn only_a_driven_response_carries_the_amplifier_notes() {
        let metrics = AcBodeMetrics {
            adc_db: Some(-12.0),
            adc_is_dc: false,
            f3db: Some(2.5e5),
            ..Default::default()
        };
        let margins = |text: &String| text.starts_with("Stability margins are read");
        let pole = |text: &String| text.starts_with("A(f_min) is the gain at the lowest frequency");
        let response = painted_card(metrics, ResponseKind::Response);
        assert!(response.iter().any(margins), "{response:?}");
        assert!(response.iter().any(pole), "{response:?}");
        // A signal that is 0 has no gain a lower start would read.
        let zero = AcBodeMetrics {
            adc_db: Some(f64::NEG_INFINITY),
            ..metrics
        };
        let zero = painted_card(zero, ResponseKind::Response);
        assert!(!zero.iter().any(pole), "{zero:?}");
        assert!(response.iter().any(|text| text == "Unity-gain freq"));

        let conversion = painted_card(
            metrics,
            ResponseKind::Conversion(Conversion {
                first_offset_hz: Some(1.0e3),
                peak: Some((-9.5, 4.0e4)),
            }),
        );
        assert!(
            conversion.iter().any(|text| text == "Peak offset"),
            "{conversion:?}"
        );
        assert!(
            !conversion
                .iter()
                .any(|text| margins(text) || pole(text) || text == "Unity-gain freq"),
            "{conversion:?}"
        );
    }

    /// The stability card reads at the reader's significant digits, not at a
    /// decimal count fixed per row.
    #[test]
    fn the_margins_read_at_the_chosen_significant_digits() {
        let margins = AcBodeMetrics {
            adc_db: Some(62.345_678),
            adc_is_dc: true,
            ugf: Some(1.234_567_8e6),
            pm_deg: Some(61.234_567),
            pm_phase_deg: Some(-118.765_433),
            f180: Some(4.567_891e6),
            gm_db: Some(12.345_678),
            f3db: Some(123.456_78),
            ..Default::default()
        };
        let policy = QuantityPresentationPolicy::default();
        let values = |digits| {
            stability_rows("Loop Gain", margins, &policy, digits)
                .into_iter()
                .map(|(_, value, _)| value)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            values(4)[1..],
            [
                "61.23\u{b0}",
                "1.235 MHz",
                "12.35 dB",
                "4.568 MHz",
                "62.35 dB"
            ]
        );
        // A degree reads to the hundredth at any digits; a frequency keeps
        // the reader's.
        assert_eq!(values(6)[1..3], ["61.23\u{b0}", "1.23457 MHz"]);
    }

    /// Every text a frame painted: its words, where they landed, what
    /// clipped them and whether they were cut short.
    type Painted = (String, egui::Rect, egui::Rect, bool);

    fn painted_text(output: &egui::FullOutput) -> Vec<Painted> {
        fn collect(shape: &egui::Shape, clip: egui::Rect, found: &mut Vec<Painted>) {
            match shape {
                egui::Shape::Text(text) if !text.galley.text().trim().is_empty() => found.push((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                    clip,
                    text.galley.elided,
                )),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, clip, found);
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, clipped.clip_rect, &mut found);
        }
        found
    }

    /// Every horizontal rule a frame painted, as its height and its span.
    fn painted_rules(output: &egui::FullOutput) -> Vec<(f32, egui::Rangef)> {
        fn collect(shape: &egui::Shape, found: &mut Vec<(f32, egui::Rangef)>) {
            match shape {
                egui::Shape::LineSegment {
                    points: [from, to], ..
                } if from.y == to.y => {
                    found.push((
                        from.y,
                        egui::Rangef::new(from.x.min(to.x), from.x.max(to.x)),
                    ));
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, found);
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut found);
        }
        found
    }

    /// `family` drawn in a `width` px inspector, its frame and probes, and
    /// the room its scroll bar's thumb takes at the panel's right edge. The
    /// inspector scrolls, as the app's does, and holds more than it shows,
    /// so its bar floats over the panel's right edge.
    fn drawn_family(
        ctx: &egui::Context,
        family: MemberFamily<'_>,
        kind: ResponseKind,
        width: f32,
    ) -> (egui::FullOutput, rspice_ui_kit::probe::Geometry, f32) {
        let policy = QuantityPresentationPolicy::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 900.0),
            )),
            ..Default::default()
        };
        let thumb = std::cell::Cell::new(f32::NAN);
        let draw = |ui: &mut Ui| {
            thumb.set(theme::scroll_thumb_room(ui));
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    rspice_ui_kit::panels::panel_body(ui, |ui| {
                        member_table(ui, family, kind, &policy, 4);
                        ui.add_space(1200.0);
                    });
                });
        };
        let _ = rspice_ui_kit::probe::pass(ctx, input(), draw);
        let (output, geometry) = rspice_ui_kit::probe::pass(ctx, input(), draw);
        (output, geometry, thumb.get())
    }

    /// The family table drawn at `width` in a scrolled inspector: one head
    /// row ruled above and below across the panel, four columns from its
    /// left edge that end inside it under the floating scroll bar, the room
    /// they leave after the last, `whole` painted whole, no word cut
    /// short or clipped, and every word clear of the bar's thumb.
    fn assert_fits(family: MemberFamily<'_>, kind: ResponseKind, width: f32, whole: &[&str]) {
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let members = family.members;
        let (output, geometry, thumb) = drawn_family(&ctx, family, kind, width);
        assert!(thumb > 0.0, "the scroll bar's thumb takes room: {thumb}");
        let columns: Vec<Vec<egui::Rect>> = (0..5)
            .map(|column| geometry.all(&format!("table.cell.{column}")))
            .collect();
        assert!(
            columns[..4]
                .iter()
                .all(|cells| cells.len() == members.len())
                && columns[4].is_empty(),
            "at {width} px every member draws a row in four columns and no more"
        );
        let edges = |column: usize| {
            let cells = &columns[column];
            (
                cells
                    .iter()
                    .map(|cell| cell.left())
                    .fold(f32::INFINITY, f32::min),
                cells
                    .iter()
                    .map(|cell| cell.right())
                    .fold(f32::NEG_INFINITY, f32::max),
            )
        };
        assert_eq!(
            edges(0).0,
            0.0,
            "at {width} px the table starts at the panel's edge"
        );
        // The kit's columns stop at their fitted widths; the room they leave
        // stays after the last one, inside the panel.
        assert!(
            edges(3).1 <= width + 0.5,
            "at {width} px the last column ends at {}, past the panel's edge",
            edges(3).1
        );
        for column in 0..3 {
            let (left, right) = edges(column);
            assert!(
                (right - edges(column + 1).0).abs() <= 0.5 && left < right,
                "at {width} px column {column} runs {left}..{right}, not up to its neighbour"
            );
        }

        // One head row, ruled above and below from edge to edge.
        assert!(
            geometry.all("table.band").is_empty(),
            "at {width} px the head has no band"
        );
        let heads: Vec<egui::Rect> = (0..4)
            .flat_map(|column| geometry.all(&format!("table.head.{column}")))
            .collect();
        assert_eq!(
            heads.len(),
            4,
            "at {width} px the head is one row of four cells"
        );
        let head = heads[0];
        assert!(
            heads.iter().all(|cell| cell.y_range() == head.y_range()),
            "at {width} px the head cells share one row: {heads:?}"
        );
        assert!(
            (heads[3].right() - edges(3).1).abs() <= 0.5,
            "at {width} px the last head cell ends at {}, not with its column at {}",
            heads[3].right(),
            edges(3).1
        );
        // The rule above stands on the pixel row over the head, the rule
        // below on its last; one line each, not two side by side.
        let rules = painted_rules(&output);
        let across = |y: f32| {
            rules
                .iter()
                .filter(|(at, span)| (at - y).abs() <= 0.25 && span.min <= 0.0 && span.max >= width)
                .count()
        };
        for (edge, y) in [("above", head.top() - 0.5), ("below", head.bottom() - 0.5)] {
            assert_eq!(
                across(y),
                1,
                "at {width} px the head is ruled {edge} across the panel once: {rules:?}"
            );
        }
        assert_eq!(
            across(head.top() + 0.5),
            0,
            "at {width} px the rule above the head is one line: {rules:?}"
        );

        let texts = painted_text(&output);
        for figure in whole {
            assert!(
                texts.iter().any(|(text, _, _, _)| text == figure),
                "at {width} px {figure} is painted whole: {texts:?}"
            );
        }
        for (text, landed, clip, elided) in &texts {
            assert!(!elided, "at {width} px {text:?} is cut short");
            assert!(
                landed.left() >= clip.left() - 0.5
                    && landed.right() <= clip.right() + 0.5
                    && landed.left() >= 0.0
                    && landed.right() <= width,
                "at {width} px {text:?} at {landed:?} is clipped by {clip:?}"
            );
            assert!(
                landed.right() <= width - thumb + 0.5,
                "at {width} px {text:?} ends at {} under the scroll bar's thumb",
                landed.right()
            );
        }
    }

    /// A Monte Carlo family of a buffer, some of whose trials never fall
    /// 3 dB in the sweep and none of which cross unity, beside dead trials
    /// with no gain at all, reads whole in the narrowest inspector the app
    /// allows, a 300 px one, the default and the widest, under its floating
    /// scroll bar, its members headed "Trial". A family of an amplifier,
    /// every figure reached, reads whole from 300 px.
    #[test]
    fn a_family_table_fits_a_narrow_inspector_with_members_that_reach_nothing() {
        let trials: Vec<MemberResponse> = (0..13)
            .map(|index| MemberResponse {
                name: if index == 0 {
                    "nominal".to_owned()
                } else {
                    format!("trial {index}")
                },
                metrics: AcBodeMetrics {
                    adc_db: Some(if index % 2 == 0 {
                        f64::NEG_INFINITY
                    } else {
                        -6.444
                    }),
                    adc_is_dc: index != 3,
                    f3db: (index % 3 == 1).then_some(123.456e6),
                    ..Default::default()
                },
                peak_db: None,
            })
            .collect();
        let trials = MemberFamily {
            unread: None,
            quantities: None,
            noun: "Trial",
            members: &trials,
        };
        for width in [278.0, 300.0, 312.0, 440.0] {
            assert_fits(
                trials,
                ResponseKind::Response,
                width,
                &[
                    "Trial",
                    "\u{2212}inf dB",
                    "\u{2212}6.44 dB",
                    "123.5 MHz",
                    "nominal",
                    "trial 12",
                ],
            );
        }
        let amplifier: Vec<MemberResponse> = (1..=13)
            .map(|index| MemberResponse {
                name: format!("trial {index}"),
                metrics: AcBodeMetrics {
                    adc_db: Some(40.0),
                    adc_is_dc: true,
                    f3db: Some(123.456e3),
                    unity_gain: (index % 4 != 1).then_some(12.3456e6),
                    ..Default::default()
                },
                peak_db: None,
            })
            .collect();
        let amplifier = MemberFamily {
            unread: None,
            quantities: None,
            noun: "Trial",
            members: &amplifier,
        };
        for width in [300.0, 312.0, 440.0] {
            assert_fits(
                amplifier,
                ResponseKind::Response,
                width,
                &["40.00 dB", "123.5 kHz", "12.35 MHz", "trial 13"],
            );
        }
    }

    /// A conversion's family reads each member's gain at the first offset,
    /// its peak gain and where it falls 3 dB from the first offset's gain,
    /// whole from the narrowest inspector: no member reads a unity-gain
    /// crossing.
    #[test]
    fn a_conversion_family_reads_its_members_gain_peak_and_fall() {
        let loads: Vec<MemberResponse> = [
            ("500", -14.0, -11.5),
            ("1k", -9.0, -6.5),
            ("2k", -4.0, -1.5),
        ]
        .into_iter()
        .map(|(name, first, peak)| MemberResponse {
            name: name.to_owned(),
            metrics: AcBodeMetrics {
                adc_db: Some(first),
                adc_is_dc: true,
                f3db: Some(2.5e5),
                unity_gain: Some(9.9e6),
                ..Default::default()
            },
            peak_db: Some(peak),
        })
        .collect();
        let loads = MemberFamily {
            unread: None,
            quantities: Some("rl"),
            noun: "Point",
            members: &loads,
        };
        let conversion = ResponseKind::Conversion(Conversion::default());
        for width in [278.0, 312.0, 440.0] {
            assert_fits(
                loads,
                conversion,
                width,
                &[
                    "Gain",
                    "Peak",
                    "\u{2212}3 dB",
                    "\u{2212}6.50 dB",
                    "250.0 kHz",
                ],
            );
            let ctx = egui::Context::default();
            rspice_ui_kit::Theme::default().apply(&ctx);
            let (output, _, _) = drawn_family(&ctx, loads, conversion, width);
            assert!(
                painted_text(&output)
                    .iter()
                    .all(|(text, _, _, _)| text != "Unity" && text != "9.900 MHz"),
                "at {width} px a conversion's member reads no unity-gain crossing"
            );
        }
    }

    /// A sweep over temperature and load heads its member column with the
    /// two quantities where they fit it, sorted or not, and with "Point"
    /// where they do not: in the narrowest inspector. No head is ever cut
    /// short.
    #[test]
    fn a_two_quantity_sweep_heads_its_members_by_what_fits() {
        let values = [
            "\u{2212}40, 1k",
            "\u{2212}40, 10k",
            "27, 1k",
            "27, 10k",
            "125, 1k",
            "125, 10k",
        ];
        let points: Vec<MemberResponse> = values
            .iter()
            .map(|value| MemberResponse {
                name: (*value).to_owned(),
                metrics: AcBodeMetrics {
                    adc_db: Some(-6.6),
                    adc_is_dc: false,
                    f3db: Some(4.121e3),
                    ..Default::default()
                },
                peak_db: None,
            })
            .collect();
        let sweep = MemberFamily {
            unread: None,
            quantities: Some("temp, rload"),
            noun: "Point",
            members: &points,
        };
        for (width, head) in [
            (278.0, "Point"),
            (300.0, "temp, rload"),
            (312.0, "temp, rload"),
            (440.0, "temp, rload"),
        ] {
            assert_fits(
                sweep,
                ResponseKind::Response,
                width,
                &[head, "\u{2212}40, 10k", "4.121 kHz"],
            );
            let ctx = egui::Context::default();
            rspice_ui_kit::Theme::default().apply(&ctx);
            let (output, _, _) = drawn_family(&ctx, sweep, ResponseKind::Response, width);
            let other = if head == "Point" {
                "temp, rload"
            } else {
                "Point"
            };
            assert!(
                painted_text(&output)
                    .iter()
                    .all(|(text, _, _, _)| text != other),
                "at {width} px the member column is headed {head:?} alone"
            );
        }
    }
}
