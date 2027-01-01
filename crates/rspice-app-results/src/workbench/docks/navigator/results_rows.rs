//! The data browser's rows: the artifacts a retained analysis yields, the
//! virtualized quantity list, and the painting of each kind of row.

use egui::{Response, ScrollArea, Ui};
use rspice_ui_kit::arranged::Noted as _;

use crate::state::{BusNotations, bus_notations};
use crate::ui::accessibility::{counted, plural_suffix};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::docks::RunDetailsDialogState;
use crate::workbench::documents::result_document::{AnalysisPresentationKey, ResultsParts};
use crate::workbench::results::commands::ResultsCommand;
use rspice_results::result_presentation::ResultArtifactPresentationKey;
use rspice_results_ui::selection::ResultBrowserSelectionKey;

use super::super::super::design_system::WorkbenchIcon;
use super::results::{
    RUN_MARK_GAP, ResultAnalysis, ResultArtifact, ResultArtifactKind, ResultRun,
    ResultSignalVirtualRow, ResultsBrowserKind, ResultsBrowserScope,
    result_browser_dataset_expanded, result_browser_group_expanded,
    result_browser_instance_expanded, results_browser_clear_filters, run_mark_slot, run_marks,
    set_result_browser_dataset_expanded, set_result_browser_group_expanded,
    set_result_browser_instance_expanded,
};
use super::results_actions::{
    execute, handle_result_row_keyboard, open_result_artifact, plot_and_inspect_signal,
    result_artifact_context_menu, result_signal_context_menu, result_signal_row_id,
    select_result_analysis_by_key, select_result_artifact, select_result_signal_by_key,
    set_result_quantities_ticked, update_result_browser_multi_selection,
};
use super::results_families::{
    ANALYSIS_LEVEL, MEMBER_LEVEL, ResultFamily, ResultMember, member_expanded, set_family_expanded,
    set_member_expanded,
};
use super::results_tree::{InstanceNode, SignalKind, TreeItem, split_hierarchy};
use crate::product::ResultDocumentId;
use rspice_app_workbench::workbench::docks::navigator::grouped_count;
use rspice_app_workbench::workbench::docks::navigator::muted;
use rspice_results_ui::waves::header::signal_words;

use crate::workbench::documents::result_document::ResultQuantityDrag;
use crate::workbench::documents::result_document::browser_plot::{
    BUS_ROW_PREFIX, EVENT_NET_ROW_PREFIX, drag_name, last_strip_models, overlay_refusal,
    plotted_signal_color,
};
pub const EXPRESSION_HEADER_HEIGHT: f32 = 24.0;
pub const SIGNAL_ROW_HEIGHT: f32 = 22.0;
/// The browser's row at compact density: one register, so a dock shows half
/// again as many signals as the 36 px two-register row did. Every row of the
/// list, heads included, shares it, because the list is virtualized against
/// one stride.
pub const RESULT_QUANTITY_ROW_HEIGHT: f32 = 22.0;
/// The same row at relaxed density.
const RESULT_QUANTITY_ROW_HEIGHT_RELAXED: f32 = 24.0;
const RESULT_BROWSER_VIRTUALIZATION_THRESHOLD: usize = 250;
pub(super) const RESULT_BROWSER_RENDER_WINDOW_ROWS: usize = 120;
const RESULT_BROWSER_OVERSCAN_ROWS: usize = 20;

/// The height of every row the data browser lists: 22 px at compact density
/// and 24 px at relaxed, under a finger too. The interface scale zooms text
/// and row together, so a row that holds its text at one scale holds it at
/// all of them.
pub(crate) fn result_browser_row_height(t: &Tokens) -> f32 {
    match t.density {
        crate::ui::tokens::Density::Compact => RESULT_QUANTITY_ROW_HEIGHT,
        crate::ui::tokens::Density::Relaxed => RESULT_QUANTITY_ROW_HEIGHT_RELAXED,
    }
}

pub fn retained_result_artifacts(
    analysis: &crate::state::AnalysisResult,
    presentation_key: AnalysisPresentationKey,
) -> Vec<ResultArtifact> {
    use crate::state::{AnalysisResultFamilyMetadata, AnalysisResultPayload};
    use crate::workbench::ResultViewer;

    let mut artifacts = Vec::new();
    // Each bus's members, by its row's canonical name, given to the row once
    // every row is made.
    let mut bus_members: Vec<(String, Vec<String>)> = Vec::new();
    let mut push = |canonical: &str,
                    name: String,
                    kind: ResultArtifactKind,
                    count: usize,
                    unit: &str,
                    value: Option<String>,
                    viewer: ResultViewer| {
        // How much is in it and what it is in. The kind word used to be
        // printed twice over — "Array / array[12] / V" — and the row's own
        // glyph column already says which kind it is.
        // A bus row says it is one; its members are the rows beside it.
        let noun = match kind {
            _ if canonical.starts_with(BUS_ROW_PREFIX) => "",
            ResultArtifactKind::Scalar => "",
            ResultArtifactKind::Array => "value",
            ResultArtifactKind::EventStream => "event",
            ResultArtifactKind::Contribution => "contribution",
        };
        let shape = if canonical.starts_with(BUS_ROW_PREFIX) {
            "bus".to_owned()
        } else if noun.is_empty() {
            String::new()
        } else {
            format!("{} {noun}{}", grouped_count(count), plural_suffix(count))
        };
        let unit_dimension = unit.to_owned();
        let meta = match (shape.is_empty(), unit.is_empty()) {
            (true, true) => String::new(),
            (true, false) => unit.to_owned(),
            (false, true) => shape,
            (false, false) => format!("{shape} · {unit}"),
        };
        artifacts.push(ResultArtifact {
            identity: ResultArtifactPresentationKey::new(presentation_key, canonical),
            name,
            kind,
            unit: unit_dimension,
            meta,
            value,
            viewer,
            members: Vec::new(),
        });
    };

    if let Some(dc) = &analysis.dc_op {
        for (canonical, name, values, unit) in [
            (
                "dc-op/node-voltages",
                "Node voltages",
                dc.node_voltages.as_slice(),
                "V",
            ),
            (
                "dc-op/branch-currents",
                "Branch currents",
                dc.branch_currents.as_slice(),
                "A",
            ),
            (
                "dc-op/power-dissipation",
                "Device power dissipation",
                dc.power_dissipation.as_slice(),
                "W",
            ),
        ] {
            if !values.is_empty() {
                push(
                    canonical,
                    name.to_owned(),
                    ResultArtifactKind::Array,
                    values.len(),
                    unit,
                    None,
                    ResultViewer::Op,
                );
            }
        }
    }
    if let Some(report) = &analysis.device_op
        && !report.entries.is_empty()
    {
        push(
            "dc-op/device-report",
            "Device operating points".to_owned(),
            ResultArtifactKind::Array,
            report.entries.len(),
            "",
            None,
            ResultViewer::Op,
        );
    }
    if let Some(noise) = &analysis.noise_summary {
        let density = rspice_results::noise_spectrum::output_density_unit(&analysis.waveforms);
        let (output, input) = noise.rms_units(density);
        if !noise.rows.is_empty() {
            push(
                "noise/contributions",
                "Noise contributors".to_owned(),
                ResultArtifactKind::Contribution,
                noise.rows.len(),
                noise.power_unit(density),
                None,
                ResultViewer::NoiseContrib,
            );
        }
        for (canonical, name, value, unit) in [
            (
                "noise/output-rms",
                "Output noise RMS",
                noise.total_rms,
                output,
            ),
            ("noise/input-rms", "Input noise RMS", noise.input_rms, input),
        ] {
            if let Some(value) = value {
                push(
                    canonical,
                    name.to_owned(),
                    ResultArtifactKind::Scalar,
                    1,
                    unit,
                    Some(crate::ui::plot::fmt_column_reading(value, unit, 4)),
                    ResultViewer::NoiseContrib,
                );
            }
        }
    }
    if let Some(payload) = &analysis.result_payload {
        let (canonical, name, kind, count, value, viewer) = match payload {
            AnalysisResultPayload::Stb { response } => (
                "payload/stb",
                "Loop gain and margins",
                ResultArtifactKind::Array,
                response.bode_points.len(),
                Some(response.margin_assessment().to_owned()),
                ResultViewer::Bode,
            ),
            AnalysisResultPayload::Qpnoise { response } => (
                "payload/qpnoise",
                "QPNOISE results",
                ResultArtifactKind::Array,
                response
                    .points
                    .iter()
                    .flat_map(|p| &p.adjoints)
                    .flat_map(|a| &a.sensitivities)
                    .map(Vec::len)
                    .sum::<usize>(),
                Some(format!(
                    "{} frequencies · {} outputs · {} noise mechanisms",
                    response.points.len(),
                    response.outputs.len(),
                    response.contributors().len()
                )),
                ResultViewer::NoiseContrib,
            ),
            AnalysisResultPayload::Qpxf { response } => (
                "payload/qpxf",
                "QPXF transfers",
                ResultArtifactKind::Array,
                response
                    .solutions
                    .iter()
                    .flat_map(|s| &s.sensitivities)
                    .map(Vec::len)
                    .sum::<usize>()
                    + response
                        .transfers
                        .iter()
                        .map(|t| t.values.len())
                        .sum::<usize>(),
                Some(format!(
                    "{} output frequencies · {} sources × {} input tuples · output {}",
                    response.solutions.len(),
                    response.metadata.input_sources.len(),
                    response.metadata.input_lattices.len(),
                    harmonic_tuple(&response.metadata.request.output_lattice)
                )),
                ResultViewer::Table,
            ),
            AnalysisResultPayload::Hbxf { response } => (
                "payload/hbxf",
                "Periodic transfers",
                ResultArtifactKind::Array,
                response.transfers.len(),
                Some(format!(
                    "{} output frequencies · {} sources × {} input sidebands · output {}",
                    response.output_frequencies_hz.len(),
                    response.sources.len(),
                    response.sidebands.len(),
                    response.output.label()
                )),
                ResultViewer::Table,
            ),
            AnalysisResultPayload::Qpac { response } => (
                "payload/qpac",
                "QPAC response",
                ResultArtifactKind::Array,
                response
                    .unit_solutions
                    .iter()
                    .flat_map(|s| &s.spectra)
                    .map(Vec::len)
                    .sum(),
                Some(format!(
                    "{} offsets · {} signed tuples · input {} → {}",
                    response.unit_solutions.len(),
                    response.metadata.tuples.len(),
                    harmonic_tuple(&response.metadata.request.input_lattice),
                    match &response.metadata.request.output {
                        rspice_core::engine::QpacOutput::Named { lattice, .. } => {
                            format!("output {}", harmonic_tuple(lattice))
                        }
                        rspice_core::engine::QpacOutput::EverySideband { .. } => format!(
                            "every node at {} sideband tuples",
                            response.metadata.sideband_tuples().len()
                        ),
                    }
                )),
                ResultViewer::Table,
            ),
            AnalysisResultPayload::Qpss { operating_point } => (
                "payload/qpss",
                "QPSS spectrum",
                ResultArtifactKind::Array,
                operating_point.spectra().iter().map(Vec::len).sum(),
                Some(format!(
                    "{} independent tones · {} nodes · {} branch currents",
                    operating_point.config().grid.frequencies_hz.len(),
                    operating_point.node_names().len(),
                    operating_point.branch_names().len()
                )),
                ResultViewer::HarmonicBalance,
            ),
            AnalysisResultPayload::DcSweep { evidence } => (
                "payload/dc-sweep",
                "DC sweep curves",
                ResultArtifactKind::Array,
                analysis.waveforms.len(),
                Some(format!(
                    "{} · {} · {} members",
                    evidence.source,
                    evidence.direction.label(),
                    evidence.member_count()
                )),
                ResultViewer::Table,
            ),
            // An AC or noise swept over a variable: its curves, which are
            // the signals listed above it (no row of its own, below).
            AnalysisResultPayload::SweptVariable { .. } => (
                "payload/swept-variable",
                "Swept curves",
                ResultArtifactKind::Array,
                analysis.waveforms.len(),
                None,
                ResultViewer::Table,
            ),
            AnalysisResultPayload::OperatingPoint { mna_solution, .. } => (
                "payload/operating-point",
                "Operating-point solution",
                ResultArtifactKind::Array,
                mna_solution.len(),
                None,
                ResultViewer::Op,
            ),
            // The gain and each root set's qualification are the details
            // pane's; the row says how many roots the plane draws.
            AnalysisResultPayload::PoleZero { poles, zeros, .. } => (
                "payload/pole-zero",
                "Poles and zeros",
                ResultArtifactKind::Array,
                poles.len() + zeros.len() + 3,
                Some(match poles.len() + zeros.len() {
                    1 => "1 root".to_owned(),
                    roots => format!("{roots} roots"),
                }),
                ResultViewer::PoleZero,
            ),
            AnalysisResultPayload::PssFloquet {
                multipliers,
                orbit_kind,
                stability_verdict,
                ..
            } => (
                "payload/pss-floquet",
                "Floquet multipliers",
                ResultArtifactKind::Array,
                multipliers.len(),
                Some(format!(
                    "{}{} · {}",
                    counted(multipliers.len(), "multiplier", "multipliers"),
                    floquet_orbit_navigator_label(*orbit_kind),
                    floquet_verdict_navigator_label(*stability_verdict),
                )),
                floquet_sheet(multipliers.is_empty()),
            ),
            AnalysisResultPayload::Sensitivity { rows, .. } => (
                "payload/sensitivity",
                "Sensitivity coefficients",
                ResultArtifactKind::Array,
                rows.len(),
                None,
                ResultViewer::Contribution,
            ),
            // The count is the rows the study holds, not the rows times the
            // points: one variable is one artifact of the study whether it
            // was solved at one frequency or sixty-one.
            AnalysisResultPayload::SensitivityStudy { evidence } => (
                "payload/sensitivity",
                "Sensitivity coefficients",
                ResultArtifactKind::Array,
                evidence.rows.len(),
                None,
                ResultViewer::Contribution,
            ),
            AnalysisResultPayload::DcMismatch { evidence } => (
                "payload/dc-mismatch",
                "DC mismatch contributors",
                ResultArtifactKind::Contribution,
                evidence.contributors.len(),
                None,
                ResultViewer::Contribution,
            ),
            AnalysisResultPayload::AcMismatch { evidence } => (
                "payload/ac-mismatch",
                "AC mismatch contributors",
                ResultArtifactKind::Contribution,
                evidence.contributors.len(),
                None,
                ResultViewer::Contribution,
            ),
            AnalysisResultPayload::ScalarMeasurements { values } => (
                "payload/scalar-measurements",
                "Scalar result values",
                ResultArtifactKind::Scalar,
                values.len(),
                None,
                ResultViewer::Table,
            ),
            AnalysisResultPayload::TransferFunction {
                gain,
                input_resistance,
                output_resistance,
                ..
            } => (
                "payload/transfer-function",
                "Transfer-function scalars",
                ResultArtifactKind::Scalar,
                [gain, input_resistance, output_resistance]
                    .into_iter()
                    .filter(|value| value.is_some())
                    .count(),
                None,
                ResultViewer::TransferFunction,
            ),
            AnalysisResultPayload::FftSpectrum { spectrum } => (
                "payload/recorded-fft",
                "Recorded FFT spectrum",
                ResultArtifactKind::Array,
                spectrum.bin_count(),
                Some(format!(
                    "{} · {} points · {}",
                    spectrum.output,
                    grouped_count(spectrum.point_count),
                    spectrum.window
                )),
                ResultViewer::HarmonicBalance,
            ),
            AnalysisResultPayload::TransientEvents {
                digital_traces,
                real_traces,
                digital_buses,
                current_impulses,
                ..
            } => {
                // One child row per declaration, under the artifact that
                // carries them: a bus is a node of the browser in its own
                // right — it is what the Events sheet lists and what a dump
                // writes as one vector — and its members are the traces
                // already listed beside it, so the row states its range and
                // that it is a bus rather than repeating them.
                for bus in digital_buses {
                    let label = format!("{}[{}:{}]", bus.name, bus.msb, bus.lsb);
                    push(
                        &format!("{BUS_ROW_PREFIX}{label}"),
                        format!("{} [{}:{}]", bus.name, bus.msb, bus.lsb),
                        ResultArtifactKind::EventStream,
                        bus.members.len(),
                        "",
                        None,
                        ResultViewer::Events,
                    );
                    bus_members.push((format!("{BUS_ROW_PREFIX}{label}"), bus.members.clone()));
                }
                // A net with no column of its own is plotted from its row
                // here, as a column is from its row among the signals. The
                // row is named by the net alone: its mark says what it is.
                let nets = digital_traces
                    .iter()
                    .map(|trace| ("D", &trace.node_name, trace.points.len()))
                    .chain(
                        real_traces
                            .iter()
                            .map(|trace| ("E", &trace.node_name, trace.points.len())),
                    );
                for (prefix, net, points) in nets {
                    let column = format!("{prefix}({net})");
                    if analysis
                        .waveforms
                        .iter()
                        .any(|waveform| waveform.name == column)
                    {
                        continue;
                    }
                    push(
                        &format!("{EVENT_NET_ROW_PREFIX}{column}"),
                        net.clone(),
                        ResultArtifactKind::EventStream,
                        points,
                        "",
                        None,
                        ResultViewer::Events,
                    );
                }
                (
                    "payload/transient-events",
                    "Committed transient events",
                    ResultArtifactKind::EventStream,
                    digital_traces
                        .iter()
                        .map(|trace| trace.points.len())
                        .sum::<usize>()
                        + real_traces
                            .iter()
                            .map(|trace| trace.points.len())
                            .sum::<usize>()
                        + current_impulses.as_ref().map_or(0, |history| {
                            history
                                .traces
                                .iter()
                                .map(|trace| trace.points.len())
                                .sum::<usize>()
                        }),
                    None,
                    ResultViewer::Events,
                )
            }
        };
        // DC metadata alone lives in the inspector; this table route requires
        // retained curves to display. The raw MNA solution is the node
        // voltages and branch currents listed above it, so it has no row of
        // its own, and neither has a sweep over a variable, whose curves are
        // the signals listed above it and whose axis the caption states.
        let duplicates_a_row = matches!(
            payload,
            AnalysisResultPayload::OperatingPoint { .. }
                | AnalysisResultPayload::SweptVariable { .. }
        );
        let needs_curves = matches!(payload, AnalysisResultPayload::DcSweep { .. }) && count == 0;
        if !duplicates_a_row && !needs_curves {
            push(canonical, name.to_owned(), kind, count, "", value, viewer);
        }
    }
    if let Some(metadata) = &analysis.family_metadata {
        let (name, count, viewer) = match metadata {
            AnalysisResultFamilyMetadata::Parametric { sweep_values, .. } => {
                ("Sweep values", sweep_values.len(), ResultViewer::Sweep)
            }
            AnalysisResultFamilyMetadata::Corner { x_values, .. } => {
                ("Corner list", x_values.len(), ResultViewer::Sweep)
            }
            AnalysisResultFamilyMetadata::MonteCarlo { variables, .. } => (
                "Monte Carlo source samples",
                variables
                    .iter()
                    .map(|variable| variable.samples.len())
                    .sum(),
                ResultViewer::Hist,
            ),
            AnalysisResultFamilyMetadata::Optimization { iterations, .. } => (
                "Optimization iterations",
                iterations.len(),
                ResultViewer::Optimization,
            ),
            AnalysisResultFamilyMetadata::PeriodicNoise { .. } => {
                ("Periodic noise", 1, ResultViewer::PhaseNoise)
            }
            AnalysisResultFamilyMetadata::SParameter {
                reference_impedances_ohm,
                ..
            } => (
                "Port reference impedances",
                reference_impedances_ohm.len(),
                ResultViewer::Smith,
            ),
        };
        push(
            "family/metadata",
            name.to_owned(),
            ResultArtifactKind::Array,
            count,
            "",
            None,
            viewer,
        );
    }
    for measurement in &analysis.measurements {
        push(
            &format!("{MEASUREMENT_ROW_PREFIX}{}", measurement.name),
            format!(".MEAS {}", measurement.name),
            ResultArtifactKind::Scalar,
            1,
            "",
            // The value in the unit the measurement implies, or bare with its
            // prefix where that is not known.
            measurement.value.map(|value| {
                let number = rspice_results::number_format::fmt_measured(
                    value,
                    measurement
                        .units
                        .as_ref()
                        .and_then(|units| units.value.symbol()),
                    4,
                );
                match analysis.open_measurement(measurement) {
                    Some(_) => rspice_results::cut_short::undecided(&number),
                    None => number,
                }
            }),
            ResultViewer::Table,
        );
    }
    let mut counts = std::collections::HashMap::with_capacity(artifacts.len());
    for artifact in &artifacts {
        *counts.entry(artifact.identity.clone()).or_insert(0_usize) += 1;
    }
    artifacts.retain(|artifact| counts.get(&artifact.identity) == Some(&1));
    for (canonical, members) in bus_members {
        if let Some(bus) = artifacts
            .iter_mut()
            .find(|artifact| artifact.identity.canonical_name() == canonical)
        {
            bus.members = members;
        }
    }
    artifacts
}

/// A mixing-product index as the reader writes it: `(1, -1)`.
fn harmonic_tuple(indices: &[i32]) -> String {
    let indices: Vec<String> = indices.iter().map(i32::to_string).collect();
    format!("({})", indices.join(", "))
}

/// Which orbit the multipliers were taken about.
/// A Floquet spectrum opens on the unit circle; an empty one has nothing to
/// draw and lists as a table.
const fn floquet_sheet(empty: bool) -> crate::workbench::ResultViewer {
    if empty {
        crate::workbench::ResultViewer::Table
    } else {
        crate::workbench::ResultViewer::Floquet
    }
}

fn floquet_orbit_navigator_label(orbit: crate::state::FloquetOrbitKindEvidence) -> String {
    match orbit {
        crate::state::FloquetOrbitKindEvidence::Driven => " · driven orbit".to_owned(),
        crate::state::FloquetOrbitKindEvidence::Autonomous => " · autonomous orbit".to_owned(),
    }
}

const fn floquet_verdict_navigator_label(
    verdict: crate::state::FloquetStabilityVerdictEvidence,
) -> &'static str {
    match verdict {
        crate::state::FloquetStabilityVerdictEvidence::Stable => "stable",
        crate::state::FloquetStabilityVerdictEvidence::Unstable => "unstable",
        crate::state::FloquetStabilityVerdictEvidence::Marginal => "marginal",
        crate::state::FloquetStabilityVerdictEvidence::Indeterminate => "indeterminate",
    }
}

/// An instance row of the signal list: the node, and the analysis it
/// belongs to.
pub(super) struct InstanceRow<'a> {
    pub(super) run: usize,
    pub(super) analysis: usize,
    pub(super) node: &'a InstanceNode,
}

/// The signal list as the reader sees it: one row per dataset, analysis,
/// open instance and listed quantity, in screen order. A run of quantities is
/// held as one span, so laying a million of them out is one entry, and a row
/// of one is made only when it is drawn.
pub(super) struct SignalRows<'a> {
    spans: Vec<RowSpan<'a>>,
    /// The screen row each span starts at.
    starts: Vec<usize>,
    pub(super) instances: Vec<InstanceRow<'a>>,
    /// Quantities under open heads, which is what "nothing matches" counts.
    pub(super) quantity_rows: usize,
    /// Whether an open analysis's listing is still being made.
    pub(super) pending: bool,
    /// Each bus row whose member nets the tree lists under it, by run,
    /// analysis and artifact, and whether it is open.
    pub(super) buses: std::collections::HashMap<(usize, usize, usize), bool>,
}

/// Rows in screen order: a head, an instance or a note is one row, a span of
/// quantities as many rows as it holds.
#[derive(Clone, Copy)]
enum RowSpan<'a> {
    One(ResultSignalVirtualRow),
    /// The quantities at one level of an analysis's tree.
    Items {
        run: usize,
        analysis: usize,
        items: &'a [TreeItem],
        depth: usize,
    },
    /// A flat list's signals, then its other results.
    Flat {
        run: usize,
        analysis: usize,
        signals: usize,
        artifacts: usize,
    },
}

impl RowSpan<'_> {
    fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Items { items, .. } => items.len(),
            Self::Flat {
                signals, artifacts, ..
            } => signals + artifacts,
        }
    }

    fn row(&self, offset: usize) -> ResultSignalVirtualRow {
        match *self {
            Self::One(row) => row,
            Self::Items {
                run,
                analysis,
                items,
                depth,
            } => match items[offset] {
                TreeItem::Signal(signal) => ResultSignalVirtualRow::Signal {
                    run,
                    analysis,
                    signal,
                    depth,
                },
                TreeItem::Artifact(artifact) => ResultSignalVirtualRow::Artifact {
                    run,
                    analysis,
                    artifact,
                    depth,
                },
            },
            Self::Flat {
                run,
                analysis,
                signals,
                ..
            } => {
                if offset < signals {
                    ResultSignalVirtualRow::Signal {
                        run,
                        analysis,
                        signal: offset,
                        depth: 0,
                    }
                } else {
                    ResultSignalVirtualRow::Artifact {
                        run,
                        analysis,
                        artifact: offset - signals,
                        depth: 0,
                    }
                }
            }
        }
    }
}

impl<'a> SignalRows<'a> {
    fn push(&mut self, span: RowSpan<'a>) {
        if span.len() > 0 {
            self.starts.push(self.len());
            self.spans.push(span);
        }
    }

    fn push_row(&mut self, row: ResultSignalVirtualRow) {
        self.push(RowSpan::One(row));
    }

    /// The rows on the list, at one row height each.
    pub(super) fn len(&self) -> usize {
        self.starts
            .last()
            .zip(self.spans.last())
            .map_or(0, |(start, span)| start + span.len())
    }

    /// Row `index` of the list, top to bottom.
    pub(super) fn row(&self, index: usize) -> ResultSignalVirtualRow {
        let span = self.starts.partition_point(|start| *start <= index) - 1;
        self.spans[span].row(index - self.starts[span])
    }

    /// The row that heads `analysis` on the list of `runs`.
    pub(super) fn head_of(
        &self,
        runs: &[ResultRun],
        analysis: AnalysisPresentationKey,
    ) -> Option<usize> {
        let heads = self.spans.iter().position(|span| {
            matches!(
                span,
                RowSpan::One(ResultSignalVirtualRow::Analysis { run, analysis: at, .. })
                    if runs[*run].analyses[*at].presentation_key == analysis
            )
        })?;
        Some(self.starts[heads])
    }

    /// Whether any quantity is on the list.
    pub(super) fn has_quantities(&self) -> bool {
        self.spans
            .iter()
            .any(|span| matches!(span, RowSpan::Items { .. } | RowSpan::Flat { .. }))
    }

    /// The quantities on screen, top to bottom: what a Shift range and "Tick
    /// visible quantities" act on, read only when one of them does.
    pub(super) fn visible_keys<'b>(&'b self, runs: &'b [ResultRun]) -> VisibleKeys<'b>
    where
        'a: 'b,
    {
        VisibleKeys {
            rows: self,
            runs,
            keys: std::cell::OnceCell::new(),
        }
    }
}

/// The keys of the quantities on the list, top to bottom, made the first
/// time something reads them.
pub(super) struct VisibleKeys<'a> {
    rows: &'a SignalRows<'a>,
    runs: &'a [ResultRun],
    keys: std::cell::OnceCell<Vec<ResultBrowserSelectionKey>>,
}

impl VisibleKeys<'_> {
    pub(super) fn keys(&self) -> &[ResultBrowserSelectionKey] {
        self.keys.get_or_init(|| {
            let runs = self.runs;
            self.rows
                .spans
                .iter()
                .flat_map(|span| (0..span.len()).map(|offset| span.row(offset)))
                .filter_map(|row| match row {
                    ResultSignalVirtualRow::Signal {
                        run,
                        analysis,
                        signal,
                        ..
                    } => {
                        let analysis = &runs[run].analyses[analysis];
                        Some(ResultBrowserSelectionKey::Waveform(
                            analysis.signals.identity(signal, analysis.presentation_key),
                        ))
                    }
                    ResultSignalVirtualRow::Artifact {
                        run,
                        analysis,
                        artifact,
                        ..
                    } => Some(ResultBrowserSelectionKey::Artifact(
                        runs[run].analyses[analysis].artifacts[artifact]
                            .identity
                            .clone(),
                    )),
                    _ => None,
                })
                .collect()
        })
    }
}

/// Lay the filtered runs out as rows. A query opens every head and every
/// instance, since each branch the filter left holds a match.
pub(super) fn signal_rows<'a>(
    ctx: &egui::Context,
    runs: &'a [ResultRun],
    active_run: Option<usize>,
    active_analysis: Option<usize>,
    filtering: bool,
) -> SignalRows<'a> {
    let mut list = SignalRows {
        spans: Vec::new(),
        starts: Vec::new(),
        instances: Vec::new(),
        quantity_rows: 0,
        pending: false,
        buses: std::collections::HashMap::new(),
    };
    for (run_position, run) in runs.iter().enumerate() {
        let run_expanded = filtering
            || result_browser_dataset_expanded(
                ctx,
                run.dataset_id,
                active_run == Some(run.run_index) || runs.len() == 1,
            );
        list.push_row(ResultSignalVirtualRow::Dataset {
            run: run_position,
            expanded: run_expanded,
        });
        if !run_expanded {
            continue;
        }
        if run.analyses.is_empty() && run.families.is_empty() {
            list.push_row(ResultSignalVirtualRow::DatasetOmission { run: run_position });
            continue;
        }
        let active = active_analysis.filter(|_| active_run == Some(run.run_index));
        for analysis in run.outside() {
            push_analysis_rows(
                ctx,
                &mut list,
                (run_position, run),
                analysis,
                active,
                filtering,
            );
        }
        for (family_position, family) in run.families.iter().enumerate() {
            list.push_row(ResultSignalVirtualRow::Family {
                run: run_position,
                family: family_position,
            });
            for (member_position, member) in family.members.iter().enumerate() {
                if member.name.is_some() {
                    let analyses = &run.analyses[member.analyses.clone()];
                    let holds_active = analyses
                        .iter()
                        .any(|analysis| active == Some(analysis.analysis_index));
                    let expanded = filtering
                        || member_expanded(ctx, analyses[0].presentation_key, holds_active);
                    list.push_row(ResultSignalVirtualRow::Member {
                        run: run_position,
                        family: family_position,
                        member: member_position,
                        expanded,
                    });
                    if !expanded {
                        continue;
                    }
                }
                for analysis in member.analyses.clone() {
                    push_analysis_rows(
                        ctx,
                        &mut list,
                        (run_position, run),
                        analysis,
                        active,
                        filtering,
                    );
                }
            }
        }
    }
    list
}

/// The head of the analysis at `analysis_position` of `run`, and while it is
/// open the quantities it holds.
fn push_analysis_rows<'a>(
    ctx: &egui::Context,
    list: &mut SignalRows<'a>,
    (run_position, run): (usize, &'a ResultRun),
    analysis_position: usize,
    active: Option<usize>,
    filtering: bool,
) {
    let analysis = &run.analyses[analysis_position];
    let expanded = filtering
        || result_browser_group_expanded(
            ctx,
            analysis.presentation_key,
            active == Some(analysis.analysis_index),
        );
    list.push_row(ResultSignalVirtualRow::Analysis {
        run: run_position,
        analysis: analysis_position,
        expanded,
    });
    if !expanded {
        return;
    }
    list.pending |= analysis.signals.pending();
    if analysis.signals.is_empty() && analysis.artifacts.is_empty() {
        list.push_row(ResultSignalVirtualRow::Omission {
            run: run_position,
            analysis: analysis_position,
        });
        return;
    }
    list.quantity_rows += analysis.signals.len() + analysis.artifacts.len();
    match analysis.signals.tree() {
        Some(tree) => push_instance_rows(
            ctx,
            list,
            (run_position, analysis_position),
            (analysis.presentation_key, &analysis.artifacts),
            tree,
            0,
            filtering,
        ),
        None => list.push(RowSpan::Flat {
            run: run_position,
            analysis: analysis_position,
            signals: analysis.signals.len(),
            artifacts: analysis.artifacts.len(),
        }),
    }
}

/// One level of an analysis's tree: its instances, each followed by what it
/// owns while it is open, then the quantities that sit at this level, a bus
/// followed by its member nets while it is open.
fn push_instance_rows<'a>(
    ctx: &egui::Context,
    list: &mut SignalRows<'a>,
    (run, analysis): (usize, usize),
    (analysis_key, artifacts): (AnalysisPresentationKey, &[ResultArtifact]),
    node: &'a InstanceNode,
    depth: usize,
    filtering: bool,
) {
    for child in &node.children {
        let expanded = filtering || result_browser_instance_expanded(ctx, analysis_key, &child.key);
        list.instances.push(InstanceRow {
            run,
            analysis,
            node: child,
        });
        list.push_row(ResultSignalVirtualRow::Instance {
            instance: list.instances.len() - 1,
            depth,
            expanded,
        });
        if expanded {
            push_instance_rows(
                ctx,
                list,
                (run, analysis),
                (analysis_key, artifacts),
                child,
                depth + 1,
                filtering,
            );
        }
    }
    let mut start = 0;
    for (position, item) in node.items.iter().enumerate() {
        let (TreeItem::Artifact(artifact), Some(members)) = (*item, node.members_of(*item)) else {
            continue;
        };
        list.push(RowSpan::Items {
            run,
            analysis,
            items: &node.items[start..=position],
            depth,
        });
        start = position + 1;
        let expanded = filtering
            || artifacts.get(artifact).is_some_and(|bus| {
                result_browser_instance_expanded(ctx, analysis_key, bus.identity.canonical_name())
            });
        list.buses.insert((run, analysis, artifact), expanded);
        if expanded {
            list.push(RowSpan::Items {
                run,
                analysis,
                items: members,
                depth: depth + 1,
            });
        }
    }
    list.push(RowSpan::Items {
        run,
        analysis,
        items: &node.items[start..],
        depth,
    });
}

/// Waveform `index` of `analysis` as its run holds it now, where the analysis
/// still stands where the browser's rows were built from it.
fn retained_waveform<'a>(
    state: &'a ResultsParts<'_>,
    run: &ResultRun,
    analysis: &ResultAnalysis,
    index: usize,
) -> Option<&'a crate::state::RetainedTrace> {
    let retained = state
        .model
        .simulation
        .retained
        .runs
        .get(run.run_index)
        .filter(|retained| retained.dataset_id == run.dataset_id)?;
    retained
        .analyses
        .get(analysis.analysis_index)
        .filter(|held| {
            AnalysisPresentationKey::new(retained.dataset_id, held) == analysis.presentation_key
        })?
        .waveforms
        .get(index)
}

pub(super) fn show_virtualized_result_signals(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_details: &mut Option<Box<RunDetailsDialogState>>,
    shown_document: Option<ResultDocumentId>,
    runs: &[ResultRun],
    list: &SignalRows<'_>,
    // The row to bring into view, with the first of what stands under it.
    bring_into_view: Option<usize>,
    active_run: Option<usize>,
    active_analysis: Option<usize>,
    selected_trace: Option<&rspice_results_ui::selection::SelectedResultTrace>,
    selected_artifact: Option<&ResultArtifactPresentationKey>,
    ordered_visible: &VisibleKeys<'_>,
    ticked: &super::results::TickedQuantities,
    filtering: bool,
    kind: ResultsBrowserKind,
    scope: ResultsBrowserScope,
) {
    // A row labels the conductor the design drew; its identity stays the deck
    // name the engine answered under.
    let notations = bus_notations(&state.model.workspace, &state.model.schematic);
    let marks = run_marks(state, runs);
    // The run's rows read as shown only while Results shows the run: a saved
    // document's tab is in front, though its pane reads a run, until a row
    // picks the run and brings its tab forward.
    let active_run = active_run.filter(|_| shown_document.is_none());
    // The Nyquist sheet draws the loop gain's two parts as one locus, and
    // the pole-zero map its roots: neither draws a row as a curve.
    let curves_drawn = !matches!(
        state.results.session.viewer,
        crate::workbench::ResultViewer::Nyquist | crate::workbench::ResultViewer::PoleZero
    );
    let rows = list.len();
    let signal_rows = list.quantity_rows;

    let row_height = result_browser_row_height(&Tokens::get(ui.ctx()));
    let list_height = ui
        .available_height()
        .max(row_height)
        .min(row_height * RESULT_BROWSER_RENDER_WINDOW_ROWS as f32);
    ScrollArea::vertical()
        .id_salt("workbench.results.navigator")
        .auto_shrink([false, true])
        .max_height(list_height)
        .show_viewport(ui, |ui, viewport| {
            // Rows abut, as a tree's do: the row is the stride.
            ui.spacing_mut().item_spacing.y = 0.0;
            let row_stride = row_height;
            ui.set_height(row_stride * rows as f32);
            if let Some(row) = bring_into_view {
                const WITH_IT: f32 = 6.0;
                let head = ui.max_rect().top() + row as f32 * row_stride;
                let rows = egui::Rect::from_x_y_ranges(
                    ui.max_rect().x_range(),
                    head..=head + WITH_IT * row_stride,
                );
                ui.scroll_to_rect(rows, None);
            }
            let mut visible_start = (viewport.min.y / row_stride).floor().max(0.0) as usize;
            let visible_end = ((viewport.max.y / row_stride).ceil() as usize + 1).min(rows);
            if visible_end == rows {
                let visible_count = visible_end.saturating_sub(visible_start);
                visible_start = rows.saturating_sub(visible_count);
            }
            let (render_start, render_end) = if rows >= RESULT_BROWSER_VIRTUALIZATION_THRESHOLD {
                (
                    visible_start.saturating_sub(RESULT_BROWSER_OVERSCAN_ROWS),
                    visible_end
                        .saturating_add(RESULT_BROWSER_OVERSCAN_ROWS)
                        .min(rows),
                )
            } else {
                (0, rows)
            };
            let y_min = ui.max_rect().top() + render_start as f32 * row_stride;
            let y_max = ui.max_rect().top() + render_end as f32 * row_stride;
            let render_rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), y_min..=y_max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(render_rect), |ui| {
                ui.skip_ahead_auto_ids(render_start);
                for row in (render_start..render_end).map(|index| list.row(index)) {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), row_height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| match row {
                            ResultSignalVirtualRow::Dataset { run, expanded } => {
                                let mark = marks[run].as_ref();
                                let run = &runs[run];
                                let count = run.counted_signals();
                                let (head, slot) = result_browser_analysis_head(
                                    ui,
                                    None,
                                    HeadLabel::Run {
                                        name: &run.name,
                                        label: &run.label,
                                        mark: mark.map(|mark| mark.width(ui)),
                                    },
                                    "",
                                    Some((count, count)),
                                    active_run == Some(run.run_index),
                                    run.success,
                                    expanded,
                                );
                                let mut on_mark = false;
                                if let (Some(mark), Some(slot)) = (mark, slot) {
                                    let asked = mark.show_in(ui, slot, run.dataset_id);
                                    mark.apply(state, &asked);
                                    on_mark = asked.row_menu;
                                }
                                super::results_datasets::run_context_menu(
                                    &head,
                                    on_mark,
                                    state,
                                    run_details,
                                    run,
                                );
                                if head.clicked() {
                                    set_result_browser_dataset_expanded(
                                        ui.ctx(),
                                        run.dataset_id,
                                        !expanded,
                                    );
                                }
                                if let Some(expand) = fold_key(&head, expanded) {
                                    set_result_browser_dataset_expanded(
                                        ui.ctx(),
                                        run.dataset_id,
                                        expand,
                                    );
                                }
                            }
                            ResultSignalVirtualRow::DatasetOmission { run } => {
                                let run = &runs[run];
                                result_browser_virtual_omission(
                                    ui,
                                    &format!("No matches in {}", run.label),
                                    None,
                                    row_height,
                                );
                            }
                            ResultSignalVirtualRow::Family { run, family } => {
                                family_row(ui, &runs[run], &runs[run].families[family], filtering);
                            }
                            ResultSignalVirtualRow::Member {
                                run,
                                family,
                                member,
                                expanded,
                            } => {
                                let run = &runs[run];
                                let active =
                                    active_analysis.filter(|_| active_run == Some(run.run_index));
                                member_row(
                                    ui,
                                    &run.families[family].members[member],
                                    &run.analyses,
                                    active,
                                    expanded,
                                    filtering,
                                );
                            }
                            ResultSignalVirtualRow::Analysis {
                                run,
                                analysis,
                                expanded,
                            } => {
                                let run = &runs[run];
                                let analysis = &run.analyses[analysis];
                                let analysis_active = active_run == Some(run.run_index)
                                    && active_analysis == Some(analysis.analysis_index);
                                let shown = analysis.signals.len() + analysis.artifacts.len();
                                let (head, _) = result_browser_analysis_head(
                                    ui,
                                    Some(analysis.short_label),
                                    HeadLabel::Analysis {
                                        label: &analysis.label,
                                        spoken: &analysis.spoken,
                                        level: analysis.level,
                                    },
                                    &analysis.domain,
                                    Some((shown, analysis.total_signals)),
                                    analysis_active,
                                    analysis.success,
                                    expanded,
                                );
                                // The retained fraction is the head's whole
                                // statement about scope; its reason rides the
                                // tooltip rather than a word beside the number.
                                let head = if shown == analysis.total_signals {
                                    head
                                } else {
                                    head.on_hover_text(format!(
                                        "{shown} listed of {} retained · {}",
                                        analysis.total_signals, analysis.data_state.note
                                    ))
                                };
                                if head.clicked() {
                                    if !filtering {
                                        set_result_browser_group_expanded(
                                            ui.ctx(),
                                            analysis.presentation_key,
                                            !expanded,
                                        );
                                    }
                                    select_result_analysis_by_key(state, analysis.presentation_key);
                                }
                                if let Some(expand) = fold_key(&head, expanded) {
                                    set_result_browser_group_expanded(
                                        ui.ctx(),
                                        analysis.presentation_key,
                                        expand,
                                    );
                                }
                            }
                            ResultSignalVirtualRow::Omission { run, analysis } => {
                                let analysis = &runs[run].analyses[analysis];
                                let (reason, why) = if analysis.signals.pending() {
                                    ("Listing signals\u{2026}", None)
                                } else if analysis.total_signals == 0 && !analysis.success {
                                    ("It failed, so it has no signals", None)
                                } else if analysis.total_signals == 0 && analysis.stopped {
                                    ("It was stopped, so it has no signals", None)
                                } else if analysis.total_signals == 0
                                    && analysis.domain == "scalar solution"
                                {
                                    ("Values are in the OP sheet", None)
                                } else if analysis.total_signals == 0 {
                                    (
                                        "No signals were kept",
                                        Some(
                                            "No signals were kept. Place a probe or change Output \
                                             selection, then run again.",
                                        ),
                                    )
                                } else {
                                    ("Hidden by the filter", None)
                                };
                                result_browser_virtual_omission(ui, reason, why, row_height);
                            }
                            ResultSignalVirtualRow::Instance {
                                instance,
                                depth,
                                expanded,
                            } => {
                                let row = &list.instances[instance];
                                let within = runs[row.run].analyses[row.analysis].level;
                                let depth = depth + within - ANALYSIS_LEVEL;
                                instance_row(ui, state, runs, row, depth, expanded, &notations);
                            }
                            ResultSignalVirtualRow::Signal {
                                run,
                                analysis,
                                signal,
                                depth,
                            } => {
                                let result_run = &runs[run];
                                let analysis = &result_run.analyses[analysis];
                                let in_tree = analysis.signals.tree().is_some();
                                let signal = analysis.signals.signal(
                                    signal,
                                    analysis.presentation_key,
                                    retained_waveform(
                                        state,
                                        result_run,
                                        analysis,
                                        analysis.signals.waveform_index(signal),
                                    ),
                                );
                                let signal = &signal;
                                let shown = notations.display(&signal.name);
                                // Under an instance a row names the signal inside
                                // it; the instance rows above it carry the path. A
                                // form of a signal reads in the legend's words.
                                // A module's port current and internal node
                                // read by the name inside the module; the
                                // mark and the right column say what each is.
                                let inside = in_tree
                                    .then(|| module_quantity(ui.ctx(), state.model, signal))
                                    .flatten();
                                let label = if in_tree {
                                    let leaf = split_hierarchy(&shown).leaf;
                                    match inside {
                                        Some(_) => {
                                            super::results_tree::leaf_inside(&leaf).to_owned()
                                        }
                                        None => signal_words(&leaf).into_owned(),
                                    }
                                } else {
                                    signal_words(&shown).into_owned()
                                };
                                let shown = signal_words(&shown);
                                // A current inside a module, named by its
                                // port alone, states the name a plot or a
                                // measure reads; a variable says it is one,
                                // in its units.
                                let meta = match inside {
                                    Some(super::results_tree::ModuleLeaf::Node) => {
                                        "internal node".to_owned()
                                    }
                                    Some(super::results_tree::ModuleLeaf::PortCurrent) => {
                                        shown.clone().into_owned()
                                    }
                                    Some(super::results_tree::ModuleLeaf::Variable) => {
                                        match signal.unit.as_str() {
                                            "" | "1" => "variable".to_owned(),
                                            unit => format!("variable, {unit}"),
                                        }
                                    }
                                    None => signal.meta.clone(),
                                };
                                // A row reads in its curve's colour, or in none
                                // on a sheet that draws it as no curve of its
                                // own: the Nyquist locus is drawn of the loop
                                // gain's two parts together.
                                let color = curves_drawn.then(|| {
                                    plotted_signal_color(
                                        last_strip_models(state),
                                        &Tokens::get(ui.ctx()).color.traces,
                                        analysis.presentation_key,
                                        signal.waveform_index,
                                        &signal.color,
                                    )
                                });
                                let signal_selected = selected_trace.is_some_and(|selected| {
                                    selected.analysis_key() == analysis.presentation_key
                                        && selected.source_name() == signal.name
                                });
                                // The tick is read as the row is drawn, so ticking
                                // a signal leaves the row model as it was.
                                let signal_ticked = ticked.contains(
                                    &ResultBrowserSelectionKey::Waveform(signal.identity.clone()),
                                );
                                // A signal of another run the active run has no
                                // curve of cannot be ticked, and says why.
                                let refusal = (!signal_ticked)
                                    .then(|| overlay_refusal(state, &signal.identity))
                                    .flatten();
                                let responses = result_quantity_row(
                                    ui,
                                    result_signal_row_id(&ResultBrowserSelectionKey::Waveform(
                                        signal.identity.clone(),
                                    )),
                                    RowLabel {
                                        name: &label,
                                        // Spoken and explained as it is shown.
                                        full_name: &shown,
                                        kind: match inside {
                                            Some(super::results_tree::ModuleLeaf::Variable) => {
                                                SignalKind::Variable
                                            }
                                            _ => signal.kind,
                                        },
                                        indent: depth + analysis.level - ANALYSIS_LEVEL,
                                        identifier: true,
                                        // A port's current says the name a
                                        // deck reads it by.
                                        meta_identifier: inside
                                            == Some(super::results_tree::ModuleLeaf::PortCurrent),
                                    },
                                    &meta,
                                    signal.value.as_deref(),
                                    color,
                                    signal_selected,
                                    (signal_ticked, refusal),
                                );
                                if responses.selection.drag_started() {
                                    start_browser_drag(
                                        ui.ctx(),
                                        ResultBrowserSelectionKey::Waveform(
                                            signal.identity.clone(),
                                        ),
                                        ticked,
                                        state,
                                    );
                                }
                                if responses.check.clicked() {
                                    let modifiers = ui.input(|input| input.modifiers);
                                    update_result_browser_multi_selection(
                                        state,
                                        &ResultBrowserSelectionKey::Waveform(
                                            signal.identity.clone(),
                                        ),
                                        ordered_visible,
                                        modifiers,
                                    );
                                }
                                if responses.selection.clicked() {
                                    let modifiers = ui.input(|input| input.modifiers);
                                    if modifiers.shift || modifiers.command || modifiers.ctrl {
                                        update_result_browser_multi_selection(
                                            state,
                                            &ResultBrowserSelectionKey::Waveform(
                                                signal.identity.clone(),
                                            ),
                                            ordered_visible,
                                            modifiers,
                                        );
                                    } else {
                                        state.results.session.set_browser_range_anchor(
                                            ResultBrowserSelectionKey::Waveform(
                                                signal.identity.clone(),
                                            ),
                                        );
                                    }
                                    select_result_signal_by_key(state, &signal.identity);
                                }
                                if responses.selection.double_clicked() {
                                    plot_and_inspect_signal(state, &signal.identity);
                                }
                                if responses.check.clicked() || responses.selection.clicked() {
                                    responses.selection.request_focus();
                                }
                                handle_result_row_keyboard(
                                    &responses.selection,
                                    state,
                                    &ResultBrowserSelectionKey::Waveform(signal.identity.clone()),
                                    ordered_visible,
                                    |state| plot_and_inspect_signal(state, &signal.identity),
                                );
                                result_signal_context_menu(
                                    &responses.selection,
                                    state,
                                    &signal.identity,
                                    signal_ticked,
                                );
                            }
                            ResultSignalVirtualRow::Artifact {
                                run,
                                analysis,
                                artifact,
                                depth,
                            } => {
                                let bus = list.buses.get(&(run, analysis, artifact)).copied();
                                let analysis = &runs[run].analyses[analysis];
                                let in_tree = analysis.signals.tree().is_some();
                                let artifact = &analysis.artifacts[artifact];
                                let full_name = drawn_artifact_name(artifact, &notations);
                                let measurement = artifact
                                    .identity
                                    .canonical_name()
                                    .starts_with(MEASUREMENT_ROW_PREFIX);
                                let label = if in_tree && depth > 0 && !measurement {
                                    let leaf = split_hierarchy(
                                        &notations.display(artifact_hierarchical_name(artifact)),
                                    )
                                    .leaf;
                                    // A net under its instance reads by its
                                    // name, a bus with its range apart, as the
                                    // top level names them.
                                    spaced_range(super::results_tree::leaf_inside(&leaf))
                                } else {
                                    full_name.clone()
                                };
                                let selection_key =
                                    ResultBrowserSelectionKey::Artifact(artifact.identity.clone());
                                let selected = selected_artifact == Some(&artifact.identity);
                                // A whole payload's summary is a detail that
                                // yields to the row's name, not a reading.
                                let (meta, value) = match artifact.value.as_deref() {
                                    Some(summary)
                                        if sheet_drawn_payload(
                                            artifact.identity.canonical_name(),
                                        ) =>
                                    {
                                        (summary, None)
                                    }
                                    value => (artifact.meta.as_str(), value),
                                };
                                let responses = result_artifact_row(
                                    ui,
                                    result_signal_row_id(&selection_key),
                                    RowLabel {
                                        name: &label,
                                        full_name: &full_name,
                                        kind: artifact_signal_kind(artifact)
                                            .unwrap_or(SignalKind::Other(artifact.kind.glyph())),
                                        indent: depth + analysis.level - ANALYSIS_LEVEL,
                                        // A net, a bus and a measure are named
                                        // as the design names them; a table or
                                        // a record in words.
                                        identifier: measurement
                                            || is_plottable_artifact(
                                                artifact.identity.canonical_name(),
                                            ),
                                        meta_identifier: false,
                                    },
                                    meta,
                                    value,
                                    bus,
                                    selected,
                                    // The tick is the one the count above reads: an
                                    // event net's or a bus's row is ticked while its
                                    // lane is plotted, however it got there, and a
                                    // payload's while its sheet draws it.
                                    (
                                        ticked.contains(&selection_key),
                                        ticked.partial_buses.contains(&selection_key),
                                    ),
                                );
                                if let Some(fold) = &responses.fold
                                    && fold.clicked()
                                {
                                    set_result_browser_instance_expanded(
                                        ui.ctx(),
                                        analysis.presentation_key,
                                        artifact.identity.canonical_name(),
                                        !bus.unwrap_or(false),
                                    );
                                }
                                if responses.selection.drag_started()
                                    && is_plottable_artifact(artifact.identity.canonical_name())
                                {
                                    start_browser_drag(
                                        ui.ctx(),
                                        selection_key.clone(),
                                        ticked,
                                        state,
                                    );
                                }
                                if responses.check.clicked() {
                                    update_result_browser_multi_selection(
                                        state,
                                        &selection_key,
                                        ordered_visible,
                                        ui.input(|input| input.modifiers),
                                    );
                                }
                                if responses.selection.clicked() {
                                    let modifiers = ui.input(|input| input.modifiers);
                                    if modifiers.shift || modifiers.command || modifiers.ctrl {
                                        update_result_browser_multi_selection(
                                            state,
                                            &selection_key,
                                            ordered_visible,
                                            modifiers,
                                        );
                                    } else {
                                        state
                                            .results
                                            .session
                                            .set_browser_range_anchor(selection_key.clone());
                                    }
                                    select_result_artifact(state, &artifact.identity);
                                }
                                if responses.check.clicked() || responses.selection.clicked() {
                                    responses.selection.request_focus();
                                }
                                handle_result_row_keyboard(
                                    &responses.selection,
                                    state,
                                    &selection_key,
                                    ordered_visible,
                                    |state| open_result_artifact(state, artifact, false),
                                );
                                result_artifact_context_menu(&responses.selection, state, artifact);
                            }
                        },
                    );
                }
            });
        })
        .noted(ui.ctx());

    paint_browser_drag(ui.ctx());
    // A running run lists what its live plot draws; the rest of its signals are written as it
    // goes and listed once it ends.
    let running = state.model.simulation.active_run().is_some_and(|run| {
        matches!(
            run.lifecycle,
            crate::state::SimulationRunLifecycle::Preparing
                | crate::state::SimulationRunLifecycle::Running
                | crate::state::SimulationRunLifecycle::Cancelling
        )
    });
    if running && signal_rows > 0 {
        muted(
            ui,
            "The rest of this run's signals are listed when it ends.",
        );
    }
    // Unfiltered, the heads say what each analysis holds, so a list with no
    // open quantities needs a word only when the run has none at all.
    let failed_without_signals = active_run
        .and_then(|index| runs.iter().find(|run| run.run_index == index))
        .is_some_and(|run| {
            run.analyses
                .iter()
                .all(|analysis| analysis.total_signals == 0)
                && run.analyses.iter().any(|analysis| !analysis.success)
        });
    if signal_rows == 0 && !list.pending {
        let note = if state.model.simulation.retained.runs.is_empty() {
            Some("No results yet — run a simulation")
        } else if running {
            Some("This run's signals are listed when it ends.")
        } else {
            match scope {
                ResultsBrowserScope::Recent => Some("Signals you select or show collect here."),
                ResultsBrowserScope::All if filtering => {
                    Some("No signal of the active dataset matches this filter.")
                }
                ResultsBrowserScope::All => failed_without_signals
                    .then_some("The run's analyses failed, so it has no signals."),
            }
        };
        if let Some(note) = note {
            muted(ui, note);
        }
        results_browser_clear_filters(ui, state, kind, scope);
    }
}

/// The identity prefix of a measurement's row, its name after it.
const MEASUREMENT_ROW_PREFIX: &str = "measurement/";

/// Whether a row is a whole payload its own sheet draws: the pole-zero
/// roots, a loop gain's margins, a transfer function. An event net or a bus
/// is one lane among many the reader plots, and the events they come from
/// are never drawn whole.
pub(super) fn sheet_drawn_payload(canonical: &str) -> bool {
    canonical
        .strip_prefix("payload/")
        .is_some_and(|rest| !rest.contains('/') && rest != "transient-events")
}

/// An event net's row name with its net spelled as the drawing spells it
/// (`csn` for the engine's `CSN`), and a measurement's as its
/// plan spells it (`.MEAS okt` for the engine's `OKT`); any other row keeps
/// its name.
pub(super) fn drawn_artifact_name(artifact: &ResultArtifact, notations: &BusNotations) -> String {
    let column = artifact.identity.canonical_name();
    if let Some(name) = column.strip_prefix(MEASUREMENT_ROW_PREFIX) {
        return match artifact.name.strip_suffix(name) {
            Some(directive) => format!("{directive}{}", notations.display_measurement(name)),
            None => artifact.name.clone(),
        };
    }
    let Some(net) = column
        .strip_prefix(EVENT_NET_ROW_PREFIX)
        .and_then(|column| column.get(2..))
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return artifact.name.clone();
    };
    match artifact.name.strip_suffix(net) {
        Some(noun) => format!("{noun}{}", notations.display(net)),
        None => artifact.name.clone(),
    }
}

/// What `signal` is inside a module's instance: a port's current, an
/// internal node or a variable of the module. Only where the design binds a
/// Verilog-family view at its instance, so a subcircuit's rows, and a
/// result read from a file whose names are spelled alike, keep theirs. A
/// name in amperes read bare inside an instance is a branch's current and
/// keeps its row too.
fn module_quantity(
    ctx: &egui::Context,
    model: &crate::workbench::app_state::Model,
    signal: &super::results::ResultSignal,
) -> Option<super::results_tree::ModuleLeaf> {
    use super::results_tree::ModuleLeaf;
    let leaf = super::results_tree::module_leaf(&signal.name)?;
    if leaf == ModuleLeaf::Variable && signal.kind == SignalKind::Current {
        return None;
    }
    let path = split_hierarchy(&signal.name)
        .instances
        .join(".")
        .to_ascii_lowercase();
    occurrence_cells(ctx, model)
        .get(&path)
        .is_some_and(|(_, module)| *module)
        .then_some(leaf)
}

/// The cells the design places at its instances, as
/// [`Model::occurrence_cells`](crate::workbench::app_state::Model::occurrence_cells)
/// reads them: read once a frame, and again only when the design changes.
fn occurrence_cells(
    ctx: &egui::Context,
    model: &crate::workbench::app_state::Model,
) -> std::sync::Arc<std::collections::HashMap<String, (String, bool)>> {
    type Held = (
        u64,
        Option<crate::product::ContentDigest>,
        std::sync::Arc<std::collections::HashMap<String, (String, bool)>>,
    );
    let id = egui::Id::new("results-browser-occurrence-cells");
    let pass = ctx.cumulative_pass_nr();
    let held = ctx.data(|data| data.get_temp::<Held>(id));
    if let Some((at, _, cells)) = &held
        && *at == pass
    {
        return std::sync::Arc::clone(cells);
    }
    let digest = model
        .plan_inspect_design_projection()
        .ok()
        .and_then(|projection| projection.design_digest());
    let cells = match held {
        Some((_, Some(read), cells)) if Some(read) == digest => cells,
        _ => std::sync::Arc::new(model.occurrence_cells().1),
    };
    ctx.data_mut(|data| data.insert_temp(id, (pass, digest, std::sync::Arc::clone(&cells))));
    cells
}

/// `cnt [3:0]` for `cnt[3:0]`: a bus's name with its range set apart, as its
/// row names it. Any other name stands as it is.
fn spaced_range(name: &str) -> String {
    match name
        .strip_suffix(']')
        .and_then(|rest| rest.rsplit_once('['))
    {
        Some((bus, range)) if !bus.is_empty() && !bus.ends_with(' ') && range.contains(':') => {
            format!("{bus} [{range}]")
        }
        _ => name.to_owned(),
    }
}

/// The hierarchical name an artifact row is placed in the tree by and
/// answers a pattern with: an event net's `D(net)` or `E(net)`, a bus's
/// `name[msb:lsb]`, and any other artifact its own name.
pub(super) fn artifact_hierarchical_name(artifact: &ResultArtifact) -> &str {
    let canonical = artifact.identity.canonical_name();
    canonical
        .strip_prefix(EVENT_NET_ROW_PREFIX)
        .or_else(|| canonical.strip_prefix(BUS_ROW_PREFIX))
        .unwrap_or(&artifact.name)
}

/// Whether an artifact row is one the plot can take: an event net's or a
/// bus's, which the strip draws as a lane.
pub(super) fn is_plottable_artifact(canonical: &str) -> bool {
    canonical.starts_with(EVENT_NET_ROW_PREFIX) || canonical.starts_with(BUS_ROW_PREFIX)
}

/// The kind of an artifact row that is a net or a bus; `None` for the
/// tables and records the other artifacts are.
pub(super) fn artifact_signal_kind(artifact: &ResultArtifact) -> Option<SignalKind> {
    let canonical = artifact.identity.canonical_name();
    if canonical.starts_with(BUS_ROW_PREFIX) {
        return Some(SignalKind::Bus);
    }
    let net = canonical.strip_prefix(EVENT_NET_ROW_PREFIX)?;
    Some(if net.starts_with("E(") {
        SignalKind::Real
    } else {
        SignalKind::Digital
    })
}

/// The browser keys of every quantity an instance owns, at every depth.
pub(super) fn instance_leaf_keys(
    runs: &[ResultRun],
    row: &InstanceRow<'_>,
) -> Vec<ResultBrowserSelectionKey> {
    let analysis = &runs[row.run].analyses[row.analysis];
    row.node
        .leaves()
        .into_iter()
        .map(|leaf| match leaf {
            TreeItem::Signal(index) => ResultBrowserSelectionKey::Waveform(
                analysis.signals.identity(index, analysis.presentation_key),
            ),
            TreeItem::Artifact(index) => {
                ResultBrowserSelectionKey::Artifact(analysis.artifacts[index].identity.clone())
            }
        })
        .collect()
}

/// An instance of the design in the tree: its disclosure caret, its name,
/// and how many quantities it holds. A click or the arrow keys fold it; its
/// menu plots or removes everything under it.
fn instance_row(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    runs: &[ResultRun],
    row: &InstanceRow<'_>,
    depth: usize,
    expanded: bool,
    notations: &BusNotations,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let analysis_key = runs[row.run].analyses[row.analysis].presentation_key;
    let node = row.node;
    let height = result_browser_row_height(&t);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click_and_drag(),
    );
    if response.drag_started() {
        egui::DragAndDrop::set_payload(
            ui.ctx(),
            ResultQuantityDrag {
                keys: instance_leaf_keys(runs, row),
            },
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::CollapsingHeader,
            ui.is_enabled(),
            format!(
                "{}, instance, {}, {}",
                notations.display_element(&node.path),
                counted(node.count, "quantity", "quantities"),
                if expanded { "expanded" } else { "collapsed" }
            ),
        )
    });
    if ui.is_rect_visible(rect) {
        if response.hovered() {
            ui.painter().rect_filled(rect, 0.0, c.bg_hover);
        }
        // The caret sits in its level's column, where a quantity beside it
        // has its tick, and what it folds steps one level further in.
        let caret_x = level_column(rect, depth);
        if expanded {
            WorkbenchIcon::ChevronDown
        } else {
            WorkbenchIcon::ChevronRight
        }
        .paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(caret_x, rect.center().y),
                egui::vec2(11.0, 11.0),
            ),
            c.text_faint,
        );
        let count = grouped_count(node.count);
        let count_galley = ui.painter().layout_no_wrap(
            count,
            theme::mono(tokens::FS_MICRO, FontWeight::Regular),
            c.text_faint,
        );
        let count_width = count_galley.size().x;
        ui.painter().galley(
            egui::pos2(
                rect.right() - 8.0 - count_width,
                rect.center().y - count_galley.size().y * 0.5,
            ),
            count_galley,
            c.text_faint,
        );
        let name_left = caret_x + 10.0;
        let font = theme::mono(tokens::FS_0, FontWeight::Medium);
        let room = rect.right() - 8.0 - count_width - 8.0 - name_left;
        // The engine names an instance in upper case; the tree names it as
        // the drawing places it, and then the cell the design places there.
        let name = super::super::super::design_system::elide_text(
            ui,
            &notations.display_element(&node.name),
            &font,
            room,
        );
        let drawn = ui.painter().text(
            egui::pos2(name_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            font,
            c.text,
        );
        if let Some((cell, _)) = occurrence_cells(ui.ctx(), state.model).get(&node.key) {
            let cell_font = theme::mono(tokens::FS_0, FontWeight::Regular);
            let cell_left = drawn.right() + 6.0;
            let cell = super::super::super::design_system::elide_text(
                ui,
                cell,
                &cell_font,
                room - (cell_left - name_left),
            );
            ui.painter().text(
                egui::pos2(cell_left, rect.center().y),
                egui::Align2::LEFT_CENTER,
                cell,
                cell_font,
                c.text_faint,
            );
        }
        theme::paint_focus_ring(ui, &response, rect);
    }
    if response.clicked() {
        set_result_browser_instance_expanded(ui.ctx(), analysis_key, &node.key, !expanded);
    }
    if response.has_focus() {
        let (collapse, expand) = response.ctx.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft),
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight),
            )
        });
        if (collapse && expanded) || (expand && !expanded) {
            set_result_browser_instance_expanded(ui.ctx(), analysis_key, &node.key, expand);
        }
    }
    let response = response.on_hover_text(format!(
        "{} · {}",
        notations.display_element(&node.path),
        counted(node.count, "quantity", "quantities")
    ));
    crate::ui::widgets::context_menu_popup(&response).show(|ui| {
        let plot = format!("Plot all {}", grouped_count(node.count));
        if ui.button(plot).clicked() {
            set_result_quantities_ticked(state, &instance_leaf_keys(runs, row), true);
            ui.close();
        }
        if ui.button("Remove all from the plot").clicked() {
            set_result_quantities_ticked(state, &instance_leaf_keys(runs, row), false);
            ui.close();
        }
    });
}

/// Start dragging a row: the whole ticked selection when the row is part of
/// it, the row alone otherwise, as a file manager drags.
fn start_browser_drag(
    ctx: &egui::Context,
    key: ResultBrowserSelectionKey,
    ticked: &super::results::TickedQuantities,
    state: &ResultsParts<'_>,
) {
    let keys = if ticked.len() > 1 && ticked.contains(&key) {
        ticked.ordered(state).to_vec()
    } else {
        vec![key]
    };
    egui::DragAndDrop::set_payload(ctx, ResultQuantityDrag { keys });
}

/// While rows are being dragged, their name rides beside the pointer, so
/// the reader sees what a drop will plot before letting go.
fn paint_browser_drag(ctx: &egui::Context) {
    let Some(drag) = egui::DragAndDrop::payload::<ResultQuantityDrag>(ctx) else {
        return;
    };
    let Some(pointer) = ctx.pointer_latest_pos() else {
        return;
    };
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    let t = Tokens::get(ctx);
    let text = match drag.keys.as_slice() {
        [one] => drag_name(one).to_owned(),
        many => format!("{} signals", many.len()),
    };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("workbench.results.browser-drag"),
    ));
    let galley = painter.layout_no_wrap(
        text,
        theme::mono(tokens::FS_0, FontWeight::Regular),
        t.color.text,
    );
    let rect = egui::Rect::from_min_size(
        pointer + egui::vec2(14.0, 10.0),
        galley.size() + egui::vec2(12.0, 6.0),
    );
    painter.rect_filled(rect, t.radius, t.color.bg_panel);
    painter.rect_stroke(
        rect,
        t.radius,
        egui::Stroke::new(1.0, t.color.border_strong),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + egui::vec2(6.0, 3.0), galley, t.color.text);
}

/// A note in a row's place, on one line: `why`, or the note itself when it
/// is cut short, on hover.
fn result_browser_virtual_omission(ui: &mut Ui, text: &str, why: Option<&str>, row_height: f32) {
    let t = Tokens::get(ui.ctx());
    let response = ui.add_sized(
        [ui.available_width(), row_height],
        egui::Label::new(
            egui::RichText::new(text)
                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                .color(t.color.text_dim),
        )
        .truncate(),
    );
    response.on_hover_text(why.unwrap_or(text));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResultCompletenessClass {
    Complete,
    Partial,
    Loading,
    Failed,
    Cancelled,
}

pub(super) fn result_run_operational_label(run: &crate::state::SimulationRun) -> &'static str {
    use crate::state::SimulationRunLifecycle;

    match run.lifecycle {
        SimulationRunLifecycle::Imported => "imported",
        SimulationRunLifecycle::Preparing => "loading / preparing",
        SimulationRunLifecycle::Running => "loading",
        SimulationRunLifecycle::Cancelling => "loading / cancelling",
        SimulationRunLifecycle::Completed if run.success => "ready",
        SimulationRunLifecycle::Completed | SimulationRunLifecycle::Failed => "failed",
        SimulationRunLifecycle::Aborted => "cancelled",
        SimulationRunLifecycle::Interrupted => "interrupted",
    }
}

impl ResultCompletenessClass {
    const fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Loading => "loading",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Worst first, so a rollup over several analyses can take the minimum.
    const fn severity_rank(self) -> u8 {
        match self {
            Self::Failed => 0,
            Self::Cancelled => 1,
            Self::Loading => 2,
            Self::Partial => 3,
            Self::Complete => 4,
        }
    }
}

pub(super) fn result_analysis_completeness(
    run: &crate::state::SimulationRun,
    analysis: &crate::state::AnalysisResult,
) -> ResultCompletenessClass {
    use crate::state::SimulationRunLifecycle;

    if analysis.is_live_partial() {
        return ResultCompletenessClass::Partial;
    }
    match run.lifecycle {
        SimulationRunLifecycle::Preparing
        | SimulationRunLifecycle::Running
        | SimulationRunLifecycle::Cancelling => ResultCompletenessClass::Loading,
        SimulationRunLifecycle::Completed | SimulationRunLifecycle::Failed if analysis.success => {
            ResultCompletenessClass::Complete
        }
        SimulationRunLifecycle::Aborted => ResultCompletenessClass::Cancelled,
        // An import records no lifecycle, as RSpice did not run it, but it is
        // whole: it keeps every row its source holds, and a source cut short
        // of the rows it declares is refused.
        SimulationRunLifecycle::Imported
            if analysis.success && analysis.import_source.is_some() =>
        {
            ResultCompletenessClass::Complete
        }
        SimulationRunLifecycle::Imported if analysis.success => ResultCompletenessClass::Partial,
        SimulationRunLifecycle::Completed
        | SimulationRunLifecycle::Failed
        | SimulationRunLifecycle::Interrupted
        | SimulationRunLifecycle::Imported => ResultCompletenessClass::Failed,
    }
}

/// The binding's completeness: the worst reading among the analyses it retains,
/// so a dataset row never reads complete over a failed or still-loading one.
pub(super) fn result_run_completeness(
    run: &crate::state::SimulationRun,
) -> ResultCompletenessClass {
    run.analyses
        .iter()
        .map(|analysis| result_analysis_completeness(run, analysis))
        .min_by_key(|class| class.severity_rank())
        .unwrap_or(ResultCompletenessClass::Complete)
}

pub(super) fn result_analysis_browser_status(
    run: &crate::state::SimulationRun,
    analysis: &crate::state::AnalysisResult,
    evidence_valid: bool,
) -> (&'static str, &'static str) {
    let integrity = if evidence_valid {
        "integrity verified"
    } else {
        "corrupted"
    };
    (
        integrity,
        result_analysis_completeness(run, analysis).label(),
    )
}

/// The caption under an analysis head: what it swept, over what interval.
///
/// The interval comes from the retained abscissa rather than the requested
/// setup, so a run that stopped early states the range it actually solved.
/// It names what was swept as the sheet's X axis does.
pub(super) fn result_analysis_domain(analysis: &crate::state::AnalysisResult) -> String {
    let axis = analysis.sweep_axis();
    if axis.name.is_empty() {
        return "scalar solution".to_owned();
    }
    let (sweep, unit) = (axis.noun(), axis.unit.as_str());
    let span = analysis.waveforms.first().and_then(|waveform| {
        let (start, end) = waveform.x.ends()?;
        (start.is_finite() && end.is_finite()).then(|| {
            format!(
                "{} … {}",
                sweep_endpoint(start, unit),
                sweep_endpoint(end, unit)
            )
        })
    });
    match span {
        Some(span) => format!("{sweep} · {span}"),
        None if unit.is_empty() => sweep.into_owned(),
        None => format!("{sweep} · {unit}"),
    }
}

/// One end of a swept interval. Zero stays bare: "0.00 s" spends three
/// characters restating that the sweep starts where sweeps start.
fn sweep_endpoint(value: f64, unit: &str) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        crate::ui::plot::fmt_si_significant(value, unit, 3)
    }
}

/// Human name for a retained quantity's kind, read from the same accessor
/// authority the browser's units come from. The metadata line states it once
/// per row so no row needs a repeated kind chip.
pub fn result_quantity_kind_label(name: &str, unit: &str) -> &'static str {
    if crate::workbench::documents::result_document::browser_signal_is_current(name) {
        return match unit {
            "°" => "Current phase",
            "1" | "ratio" | "%" => "Ratio",
            _ => "Current",
        };
    }
    match unit {
        "V" => "Voltage",
        "°" => "Phase",
        "W" => "Power",
        "dB" => "Magnitude",
        "1" | "ratio" | "%" => "Ratio",
        "A" => "Current",
        "V^2/Hz" => "Noise PSD",
        _ => "Quantity",
    }
}

/// The mockup's `.result-browser-manifest-row`: one retained analysis of a
/// dataset, as its kind glyph, code, and the domain it solved. It is an
/// inventory line rather than a tree row — the dataset above it is the
/// subject, and these state what that dataset contains.
pub(super) fn result_browser_manifest_row(
    ui: &mut Ui,
    glyph: &str,
    code: &str,
    spoken: &str,
    domain: &str,
    level: usize,
    selected: bool,
    ok: bool,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let height = result_browser_row_height(&t);
    let inset = 28.0 + (level - ANALYSIS_LEVEL) as f32 * LEVEL_STEP;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            format!("{spoken}, {domain}"),
        )
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    if selected {
        ui.painter().rect_filled(rect, 0.0, c.accent_dim);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, c.bg_hover);
    }
    let glyph_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + inset + 8.0, rect.center().y),
        egui::vec2(16.0, 16.0),
    );
    let glyph_color = if ok { c.accent } else { c.warn };
    ui.painter().rect_filled(glyph_rect, 3.0, c.accent_dim);
    ui.painter().text(
        glyph_rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        theme::mono(tokens::FS_MICRO, FontWeight::SemiBold),
        glyph_color,
    );
    let code_end = ui
        .painter()
        .text(
            egui::pos2(glyph_rect.right() + 6.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            code,
            theme::mono(tokens::FS_0, FontWeight::Medium),
            if selected { c.text } else { c.text_dim },
        )
        .right();
    // The domain caption keeps under 42% of the row, as the mockup bounds it.
    let domain_left = code_end + 6.0;
    let available = (rect.right() - 8.0 - domain_left).min(rect.width() * 0.42);
    if available > 24.0 {
        let galley = ui.fonts_mut(|fonts| {
            fonts.layout(
                domain.to_owned(),
                theme::sans(tokens::FS_MICRO, FontWeight::Medium),
                c.text_faint,
                available,
            )
        });
        if galley.rows.len() == 1 {
            ui.painter().galley(
                egui::pos2(
                    rect.right() - 8.0 - galley.size().x,
                    rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                c.text_faint,
            );
        }
    }
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// The mockup's `.result-browser-analysis-head`: a one-row group head whose
/// kind glyph, name, domain caption, and quantity count identify the retained
/// analysis a quantity belongs to, so no row has to repeat any of it.
/// What a group head names: a run by its name, its whole label (the start
/// it carries) said to assistive tools and shown on hover, and room for its
/// mark that wide when its data reads as anything; an analysis by its label,
/// in the mono face its code reads in.
#[derive(Clone, Copy)]
enum HeadLabel<'a> {
    Run {
        name: &'a str,
        label: &'a str,
        mark: Option<f32>,
    },
    /// An analysis's painted words, its whole name where those leave its
    /// kind to the chip, and how far in it stands.
    Analysis {
        label: &'a str,
        spoken: &'a str,
        level: usize,
    },
    /// A run's trials, corners or sweep points, or one of them, and how far
    /// in it stands.
    Points { label: &'a str, level: usize },
}

/// Whether Left or Right, pressed on the row that has the focus, folds or
/// opens what `head` heads.
fn fold_key(head: &Response, expanded: bool) -> Option<bool> {
    if !head.has_focus() {
        return None;
    }
    let (collapse, expand) = head.ctx.input_mut(|input| {
        (
            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft),
            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight),
        )
    });
    ((collapse && expanded) || (expand && !expanded)).then_some(expand)
}

/// The row of a family of `run`: `Monte Carlo · 25 trials`, which opens to
/// its members, and wears the mark of a failure while one of them failed. A
/// query that found something in it holds it open.
pub(super) fn family_row(ui: &mut Ui, run: &ResultRun, family: &ResultFamily, filtering: bool) {
    let (head, _) = result_browser_analysis_head(
        ui,
        None,
        HeadLabel::Points {
            label: &family.title,
            level: ANALYSIS_LEVEL,
        },
        "",
        None,
        family.shown,
        family.success,
        family.open,
    );
    let toggled = head
        .clicked()
        .then_some(!family.open)
        .or_else(|| fold_key(&head, family.open));
    if let Some(expanded) = toggled.filter(|_| !filtering) {
        set_family_expanded(ui.ctx(), run.dataset_id, family.key, expanded);
    }
}

/// The row of a member that several of the run's `analyses` were solved at,
/// which opens to them.
pub(super) fn member_row(
    ui: &mut Ui,
    member: &ResultMember,
    analyses: &[ResultAnalysis],
    active: Option<usize>,
    expanded: bool,
    filtering: bool,
) {
    let analyses = &analyses[member.analyses.clone()];
    let count = analyses
        .iter()
        .map(|analysis| analysis.signals.len() + analysis.artifacts.len())
        .sum();
    let (head, _) = result_browser_analysis_head(
        ui,
        None,
        HeadLabel::Points {
            label: member.name.as_deref().unwrap_or_default(),
            level: MEMBER_LEVEL,
        },
        "",
        Some((count, count)),
        analyses
            .iter()
            .any(|analysis| active == Some(analysis.analysis_index)),
        analyses.iter().all(|analysis| analysis.success),
        expanded,
    );
    let toggled = head
        .clicked()
        .then_some(!expanded)
        .or_else(|| fold_key(&head, expanded));
    if let Some(expanded) = toggled.filter(|_| !filtering) {
        set_member_expanded(ui.ctx(), analyses[0].presentation_key, expanded);
    }
}

/// A group head's response, and where a run's mark stands after its name.
type HeadResponse = (Response, Option<egui::Rect>);

fn result_browser_analysis_head(
    ui: &mut Ui,
    glyph: Option<&str>,
    head: HeadLabel<'_>,
    domain: &str,
    counts: Option<(usize, usize)>,
    selected: bool,
    ok: bool,
    expanded: bool,
) -> HeadResponse {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let height = result_browser_row_height(&t);
    // A run heads the tree; its analyses sit one level in.
    let level = match head {
        HeadLabel::Run { .. } => 0,
        HeadLabel::Analysis { level, .. } | HeadLabel::Points { level, .. } => level,
    };
    let (label, spoken, label_font, mark) = match head {
        HeadLabel::Run { name, label, mark } => (
            name,
            label,
            theme::sans(tokens::FS_0, FontWeight::Medium),
            mark,
        ),
        HeadLabel::Analysis { label, spoken, .. } => (
            label,
            spoken,
            theme::sans(tokens::FS_0, FontWeight::SemiBold),
            None,
        ),
        HeadLabel::Points { label, .. } => (
            label,
            label,
            theme::sans(tokens::FS_0, FontWeight::SemiBold),
            None,
        ),
    };
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    let response = if spoken == label {
        response
    } else {
        response.on_hover_text(spoken)
    };
    response.widget_info(|| {
        // A head with nothing to say about its data states only its name.
        let domain = if domain.is_empty() {
            String::new()
        } else {
            format!("{domain}, ")
        };
        let quantities =
            counts.map_or_else(String::new, |(count, _)| format!("{count} quantities, "));
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            format!(
                "{spoken}, {domain}{quantities}{}",
                if expanded { "expanded" } else { "collapsed" }
            ),
        )
    });
    if !ui.is_rect_visible(rect) {
        return (response, None);
    }
    // A run heads everything under it with the panel fill. An analysis is a
    // row inside its run, stepped in one level, so a run and its analyses
    // never read as peers. No rule under the run: it cut the run off from its
    // own analyses, and a tree reads its nesting by indent alone, as ViVA's
    // Results Browser does.
    if level == 0 {
        ui.painter().rect_filled(
            rect,
            0.0,
            if response.hovered() {
                c.bg_hover
            } else {
                c.bg_panel
            },
        );
    } else {
        if response.hovered() {
            ui.painter().rect_filled(rect, 0.0, c.bg_hover);
        }
    }
    let chevron_x = rect.left() + LEVEL_ZERO_CHEVRON + level as f32 * LEVEL_STEP;

    // The disclosure caret: a group with many quantities is closed by
    // default, so the panel opens as an index of the run's analyses. It is a
    // stroked chevron rather than a text glyph — the bundled faces carry no
    // U+2304, so an expanded head used to paint a missing-glyph box.
    if expanded {
        WorkbenchIcon::ChevronDown
    } else {
        WorkbenchIcon::ChevronRight
    }
    .paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(chevron_x, rect.center().y),
            egui::vec2(12.0, 12.0),
        ),
        c.text_faint,
    );

    // 16x16 kind glyph, inside the dense row's 22 px, on an analysis only: it
    // says which kind of analysis the group is, which is neither selection
    // nor status, so it is neutral. A run needs none; its band says it.
    let mut text_left = chevron_x + 10.0;
    if let Some(glyph) = glyph {
        // The box is 16 wide or as wide as its letters need: "SOA" overran
        // a square box.
        let galley = ui.painter().layout_no_wrap(
            glyph.to_owned(),
            theme::mono(tokens::FS_MICRO, FontWeight::SemiBold),
            c.text_dim,
        );
        let width = (galley.size().x + 6.0).max(16.0).round();
        let glyph_rect = egui::Rect::from_min_size(
            egui::pos2(chevron_x + 7.0, rect.center().y - 8.0),
            egui::vec2(width, 16.0),
        );
        ui.painter().rect_filled(glyph_rect, 4.0, c.bg_inset);
        ui.painter().rect_stroke(
            glyph_rect,
            4.0,
            egui::Stroke::new(1.0, c.border_strong),
            egui::StrokeKind::Inside,
        );
        ui.painter().galley(
            glyph_rect.center() - galley.size() / 2.0,
            galley,
            c.text_dim,
        );
        text_left = glyph_rect.right() + 5.0;
    }

    // `shown / retained` while a filter hides part of the group, so the head
    // never implies the analysis solved fewer quantities than it did.
    let count_text = match counts {
        None => String::new(),
        Some((count, retained)) if count == retained => count.to_string(),
        Some((count, retained)) => format!("{count} / {retained}"),
    };
    let count_width = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(
                count_text.clone(),
                theme::mono(tokens::FS_MICRO, FontWeight::Regular),
                c.text_faint,
            )
            .size()
            .x
    });
    ui.painter().text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        &count_text,
        theme::mono(tokens::FS_MICRO, FontWeight::Regular),
        c.text_faint,
    );

    // Label and domain share one baseline; the domain elides first because the
    // label is the identity the head exists to state. A run that did not
    // finish wears the mark that owns that colour, in front of its name,
    // unless its own mark after the name says so.
    if !ok && mark.is_none() {
        use crate::ui::widgets::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE};
        crate::ui::widgets::paint_problem_mark(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(text_left + PROBLEM_MARK_SIDE * 0.5, rect.center().y),
                egui::Vec2::splat(PROBLEM_MARK_SIDE),
            ),
            crate::ui::widgets::Problem::Failure,
        );
        text_left += PROBLEM_MARK_ADVANCE;
    }
    let text_right = rect.right() - 8.0 - count_width - 8.0;
    // A run's mark follows its name, so a long name elides short of the mark
    // as it does short of the count.
    let label_right = text_right - mark.map_or(0.0, |width| width + RUN_MARK_GAP);
    // A long name elides short of the count rather than painting under it.
    let label = super::super::super::design_system::elide_text(
        ui,
        label,
        &label_font,
        label_right - text_left,
    );
    let label_end = ui
        .painter()
        .text(
            egui::pos2(text_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            label_font,
            // The accent names the run on screen. Within a run, the analysis
            // the sheet is reading is in full ink and the others recede.
            match (level, selected) {
                (0, true) => c.accent,
                (0, false) | (_, true) => c.text,
                _ => c.text_dim,
            },
        )
        .right();
    let domain_left = label_end + 6.0;
    if domain_left < text_right {
        // Where the whole of it does not fit, the interval alone says more
        // than nothing.
        let interval = domain.split_once(" \u{b7} ").map(|(_, interval)| interval);
        let fitting = std::iter::once(domain).chain(interval).find_map(|text| {
            let galley = ui.painter().layout_no_wrap(
                text.to_owned(),
                theme::sans(tokens::FS_MICRO, FontWeight::Medium),
                c.text_faint,
            );
            (galley.size().x <= text_right - domain_left).then_some(galley)
        });
        if let Some(galley) = fitting {
            ui.painter().galley(
                egui::pos2(domain_left, rect.center().y - galley.size().y / 2.0),
                galley,
                c.text_faint,
            );
        }
    }
    theme::paint_focus_ring(ui, &response, rect);
    let slot = mark.map(|width| run_mark_slot(rect, label_end + RUN_MARK_GAP, width));
    (response, slot)
}

pub(super) fn expression_header(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let t = Tokens::get(ui.ctx());
    let header_height = EXPRESSION_HEADER_HEIGHT;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), header_height),
        egui::Sense::hover(),
    );
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        egui::Stroke::new(1.0, t.color.border),
    );
    // No caption: the tab above it says Expressions. The band is here for
    // the calculator at its trailing edge.
    let add_size = EXPRESSION_HEADER_HEIGHT;
    let add_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 16.0, rect.center().y),
        egui::vec2(add_size, add_size),
    );
    let response = ui.interact(
        add_rect,
        ui.id().with("add-result-expression"),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            "Open waveform calculator",
        )
    });
    if response.hovered() {
        ui.painter()
            .rect_filled(add_rect, t.radius, t.color.bg_hover);
    }
    WorkbenchIcon::Add.paint(
        ui.painter(),
        egui::Rect::from_center_size(add_rect.center(), egui::vec2(14.0, 14.0)),
        t.color.text_dim,
    );
    theme::paint_focus_ring(ui, &response, add_rect);
    if response.on_hover_text("Open calculator").clicked() {
        execute(state, ResultsCommand::WaveformCalculator.key());
    }
}

pub(super) struct SignalRowResponses {
    pub(super) selection: egui::Response,
    /// Plot membership, on an expression row's swatch. A quantity row's is
    /// its tick.
    pub(super) visibility: egui::Response,
    /// The tick, on quantity rows only.
    pub(super) check: egui::Response,
}

/// One retained quantity, in one dense register: the tick column, the kind
/// mark at the row's depth in the tree, the name, and a right-aligned
/// preview value or, without one, the typed metadata.
///
/// Each mark states exactly one fact. The tick is plot membership, and so is
/// the name's ink; the kind mark is what the quantity is. A resting list is
/// pure data, with no column of controls down the panel. `(visible,
/// refusal)`: whether the row is ticked, and why it cannot be, if so.
fn result_quantity_row(
    ui: &mut Ui,
    id: egui::Id,
    label: RowLabel<'_>,
    meta: &str,
    value: Option<&str>,
    color: Option<egui::Color32>,
    selected: bool,
    (visible, refusal): (bool, Option<&str>),
) -> SignalRowResponses {
    let name = label.full_name;
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let row_height = result_browser_row_height(&t);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), row_height),
        egui::Sense::hover(),
    );
    // On a coarse pointer there is no hover to reveal anything with, so the
    // row's actions are simply present. Hiding them behind a state a finger
    // cannot produce would put plot membership and favouriting out of reach
    // on the tablet composition entirely.
    let hovered = ui.rect_contains_pointer(rect) || t.touch;
    // The tick sits in its level's column: two levels in under its run and
    // analysis, and one more for each instance it is inside.
    let visibility_rect = tick_column(rect, label.indent);
    let selection_rect = egui::Rect::from_min_max(
        egui::pos2(visibility_rect.right(), rect.top()),
        rect.right_bottom(),
    );
    // The tick is the row's plot membership; a click anywhere else selects
    // the row for the Inspector and plots nothing.
    let check = ui.interact(
        visibility_rect,
        id.with("check"),
        if refusal.is_some() {
            egui::Sense::hover()
        } else {
            egui::Sense::click()
        },
    );
    check.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            ui.is_enabled() && refusal.is_none(),
            visible,
            format!("Plot {name}"),
        )
    });
    let selection = ui.interact(
        selection_rect,
        id.with("selection"),
        egui::Sense::click_and_drag(),
    );
    // A row is spoken as its name and the kind its mark shows, then any
    // metadata it carries.
    let kind_word = label.kind.label();
    let spoken = if meta.is_empty() {
        format!("{name}, {kind_word}")
    } else {
        format!("{name}, {kind_word}, {meta}")
    };
    selection.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            spoken.clone(),
        )
    });
    if !ui.is_rect_visible(rect) {
        return SignalRowResponses {
            selection,
            visibility: check.clone(),
            check,
        };
    }

    if selected {
        ui.painter().rect_filled(rect, 0.0, c.accent_dim);
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            c.accent,
        );
    } else if hovered {
        ui.painter().rect_filled(rect, 0.0, c.bg_hover);
    }

    let box_rect = egui::Rect::from_center_size(visibility_rect.center(), egui::vec2(13.0, 13.0));
    if visible {
        ui.painter().rect_stroke(
            box_rect,
            3.0,
            egui::Stroke::new(1.0, c.accent),
            egui::StrokeKind::Inside,
        );
        ui.painter()
            .rect_filled(box_rect.shrink(3.0), 1.0, c.accent);
    } else {
        ui.painter().rect_filled(box_rect, 3.0, c.bg_panel);
        ui.painter().rect_stroke(
            box_rect,
            3.0,
            egui::Stroke::new(
                1.0,
                if refusal.is_some() {
                    c.border
                } else {
                    c.border_strong
                },
            ),
            egui::StrokeKind::Inside,
        );
    }

    // One register: the name, and in the right column the value or, failing
    // one, the typed metadata. The name carries the trace's own colour while
    // the signal is plotted, so the list answers "which curve is this" in the
    // place the eye already is, with no swatch column. A signal that is not
    // on a pane stays neutral.
    let name_y = rect.center().y;
    let text_left = paint_kind_glyph(ui, selection_rect.left(), name_y, &label);
    let right_text = value.or((!meta.is_empty()).then_some(meta));
    paint_row_line(
        ui,
        rect,
        text_left,
        (label.name, label.identifier),
        match (visible, color) {
            (true, Some(color)) => color,
            (true, None) => c.text,
            (false, _) => c.text_dim,
        },
        right_text.map(|text| {
            (
                text,
                if visible && value.is_some() {
                    c.text_dim
                } else {
                    c.text_faint
                },
                match (value.is_some(), label.meta_identifier) {
                    (true, _) => RightText::Reading,
                    (false, true) => RightText::Identifier,
                    (false, false) => RightText::Words,
                },
            )
        }),
    );

    theme::paint_focus_ring(ui, &check, visibility_rect);
    theme::paint_focus_ring(ui, &selection, selection_rect);
    let check = check.on_hover_text(match refusal {
        Some(refusal) => refusal.to_owned(),
        None if visible => format!("Remove {name} from the plot"),
        None => format!("Plot {name}"),
    });
    let selection = selection.on_hover_text(format!("Inspect {name}"));
    SignalRowResponses {
        selection,
        visibility: check.clone(),
        check,
    }
}

/// What a dense row names and where it sits: the label it paints (the
/// signal's name inside its instance in the tree, its full name otherwise),
/// the full name it is spoken and explained by, the kind its mark shows, and
/// how many instances down the tree it is.
pub(super) struct RowLabel<'a> {
    pub(super) name: &'a str,
    pub(super) full_name: &'a str,
    pub(super) kind: SignalKind,
    pub(super) indent: usize,
    /// Whether the name is one the design gives, set as names are; a name
    /// in words is set as words.
    pub(super) identifier: bool,
    /// Whether the metadata is a name too, as a port current's `I(X1:out)`.
    pub(super) meta_identifier: bool,
}

/// How far each level of the browser steps in: a run, its analyses, their
/// quantities, then each instance's.
const LEVEL_STEP: f32 = 16.0;
/// Where the run's disclosure chevron is centred.
const LEVEL_ZERO_CHEVRON: f32 = 12.0;
/// A quantity sits two levels in, under its run and its analysis.
const LEAF_INSET: f32 = 2.0 * LEVEL_STEP;

/// The kind column: wide enough for a two-character mark such as `dB`.
const KIND_GLYPH_WIDTH: f32 = 18.0;

/// The tick column of a quantity `depth` levels further in than its run and
/// analysis put it: one for each instance it is under, and for the family
/// and the member its analysis is of.
fn tick_column(rect: egui::Rect, depth: usize) -> egui::Rect {
    let left = rect.left() + LEAF_INSET + depth as f32 * LEVEL_STEP;
    egui::Rect::from_min_max(
        egui::pos2(left.min(rect.right()), rect.top()),
        egui::pos2((left + 26.0).min(rect.right()), rect.bottom()),
    )
}

/// The centre of the column a row `depth` instances down leads with: a
/// quantity's tick, or an instance's caret.
fn level_column(rect: egui::Rect, depth: usize) -> f32 {
    tick_column(rect, depth).center().x
}

/// What a row's right column holds, which says how it is set: a reading
/// with its digits aligned, a name in the face names take, or words.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RightText {
    Reading,
    Identifier,
    Words,
}

/// Paint a row's kind mark at its indent and return where its name starts.
/// The mark is neutral ink: a kind is neither selection nor status.
fn paint_kind_glyph(ui: &Ui, left: f32, center_y: f32, label: &RowLabel<'_>) -> f32 {
    let t = Tokens::get(ui.ctx());
    let glyph_left = left;
    let center = egui::pos2(glyph_left + KIND_GLYPH_WIDTH * 0.5 - 2.0, center_y);
    let galley = ui.painter().layout_no_wrap(
        label.kind.glyph().to_owned(),
        theme::mono(tokens::FS_MICRO, FontWeight::Regular),
        t.color.text_dim,
    );
    // The mark sits in a small outlined badge, as wide as what it says.
    let badge = egui::Rect::from_center_size(
        center,
        egui::vec2(
            (galley.size().x + 6.0).clamp(12.0, KIND_GLYPH_WIDTH - 2.0),
            galley.size().y + 1.0,
        ),
    );
    ui.painter().rect_stroke(
        badge,
        3.0,
        egui::Stroke::new(1.0, t.color.border_strong),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .galley(center - galley.size() * 0.5, galley, t.color.text_dim);
    glyph_left + KIND_GLYPH_WIDTH
}

/// One line of a dense row: `name` from `left`, elided so it stops short of
/// the right column, which holds `right` flush against the row's end.
fn paint_row_line(
    ui: &Ui,
    rect: egui::Rect,
    left: f32,
    (name, identifier): (&str, bool),
    name_color: egui::Color32,
    right: Option<(&str, egui::Color32, RightText)>,
) {
    // Names the design gives and readings are set in the mono face; words
    // in the interface's.
    let face = |mono: bool| {
        if mono {
            theme::mono(tokens::FS_0, FontWeight::Regular)
        } else {
            theme::sans(tokens::FS_0, FontWeight::Regular)
        }
    };
    let font = face(identifier);
    let mut name_right = rect.right() - 8.0;
    // A value yields to the name past half the row: a long bus member list
    // must not push the identity out of its own row. A detail is drawn whole
    // in the room the whole name leaves, or not at all: cut short, it reads
    // as a fault rather than a fact.
    let right = right.and_then(|(text, color, kind)| {
        let reading = kind == RightText::Reading;
        let right_font = face(kind != RightText::Words);
        let width = ui
            .painter()
            .layout_no_wrap(text.to_owned(), right_font.clone(), color)
            .size()
            .x;
        let room = if reading {
            (name_right - left) * 0.5
        } else {
            let name_width = ui
                .painter()
                .layout_no_wrap(name.to_owned(), font.clone(), name_color)
                .size()
                .x;
            name_right - left - name_width - 8.0
        };
        (reading || width <= room).then_some((
            text,
            color,
            reading,
            right_font,
            width,
            room.max(0.0),
        ))
    });
    if let Some((text, color, reading, right_font, width, room)) = right {
        let shown = if width <= room {
            text.to_owned()
        } else {
            super::super::super::design_system::elide_text(ui, text, &right_font, room)
        };
        // A reading keeps its unit's blank prefix slot, so the column's
        // digits end at one x: `1.144  V` under `604.8 mV`.
        let slot = if reading && shown == text {
            rspice_ui_kit::widgets::table::prefix_slot_width(ui, &shown, &right_font)
        } else {
            0.0
        };
        let galley = ui
            .painter()
            .layout_job(rspice_ui_kit::widgets::table::reading_layout(
                &shown,
                right_font,
                color,
                slot,
                f32::INFINITY,
            ));
        let width = galley.size().x;
        ui.painter().galley(
            egui::pos2(name_right - width, rect.center().y - galley.size().y * 0.5),
            galley,
            color,
        );
        name_right -= width + 8.0;
    }
    let shown = elide_row_name(ui, name, &font, name_right - left);
    ui.painter().text(
        egui::pos2(left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        name_color,
    );
}

/// A row's name cut to `room`. A nested DC sweep's member keeps its quantity
/// and its `; point n]` whole and gives up the middle of its source values,
/// so members that differ only in their point never read alike. Any other
/// name is cut at its end.
fn elide_row_name(ui: &Ui, name: &str, font: &egui::FontId, room: f32) -> String {
    use super::super::super::design_system::{elide_middle, elide_text};
    use rspice_results::dc_sweep::DcSweepEvidence;
    let width = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    let member = DcSweepEvidence::split_member_point(name).and_then(|(label, _)| {
        let open = label.len() + " [".len();
        let close = name.rfind("; point ")?;
        Some((name.get(..open)?, name.get(open..close)?, &name[close..]))
    });
    let Some((head, assignments, tail)) = member else {
        return elide_text(ui, name, font, room);
    };
    if width(name) <= room {
        return name.to_owned();
    }
    let kept = elide_middle(ui, assignments, font, room - width(head) - width(tail));
    if kept.is_empty() {
        // Too narrow for even one source value: the point still decides.
        return elide_middle(ui, name, font, room);
    }
    format!("{head}{kept}{tail}")
}

struct ArtifactRowResponses {
    selection: egui::Response,
    check: egui::Response,
    /// A bus's caret, which folds its member nets.
    fold: Option<egui::Response>,
}

fn result_artifact_row(
    ui: &mut Ui,
    id: egui::Id,
    label: RowLabel<'_>,
    meta: &str,
    value: Option<&str>,
    bus: Option<bool>,
    selected: bool,
    (checked, partial): (bool, bool),
) -> ArtifactRowResponses {
    let name = label.full_name;
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let row_height = result_browser_row_height(&t);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), row_height),
        egui::Sense::hover(),
    );
    let hovered = ui.rect_contains_pointer(rect) || t.touch;
    let check_rect = tick_column(rect, label.indent);
    let selection_rect = egui::Rect::from_min_max(
        egui::pos2(check_rect.right(), rect.top()),
        rect.right_bottom(),
    );
    let check = ui.interact(check_rect, id.with("check"), egui::Sense::click());
    check.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            ui.is_enabled(),
            checked,
            format!("Select {name}"),
        )
    });
    if partial {
        ui.ctx().accesskit_node_builder(check.id, |node| {
            node.set_toggled(egui::accesskit::Toggled::Mixed);
        });
    }
    // A bus's caret hangs left of its tick with a clear gap, and right of the
    // column its instance's caret takes, so a bus reads as inside its instance
    // and its member nets' ticks, one level in, sit right of it.
    let fold = bus.map(|expanded| {
        let caret_rect = egui::Rect::from_min_max(
            egui::pos2(check_rect.center().x - 19.5, rect.top()),
            egui::pos2(check_rect.center().x - 8.5, rect.bottom()),
        );
        let fold = ui.interact(caret_rect, id.with("fold"), egui::Sense::click());
        fold.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::CollapsingHeader,
                ui.is_enabled(),
                format!(
                    "{name} bits, {}",
                    if expanded { "expanded" } else { "collapsed" }
                ),
            )
        });
        (fold, caret_rect, expanded)
    });
    let selection = ui.interact(
        selection_rect,
        id.with("selection"),
        egui::Sense::click_and_drag(),
    );
    selection.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            match label.kind {
                SignalKind::Other(_) => format!("{name}, {meta}"),
                kind => format!("{name}, {}, {meta}", kind.label()),
            },
        )
    });
    if !ui.is_rect_visible(rect) {
        return ArtifactRowResponses {
            selection,
            check,
            fold: fold.map(|(fold, _, _)| fold),
        };
    }
    if selected {
        ui.painter().rect_filled(rect, 0.0, c.accent_dim);
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            c.accent,
        );
    } else if hovered {
        ui.painter().rect_filled(rect, 0.0, c.bg_hover);
    }
    let box_rect = egui::Rect::from_center_size(check_rect.center(), egui::vec2(13.0, 13.0));
    ui.painter().rect_filled(box_rect, 3.0, c.bg_panel);
    ui.painter().rect_stroke(
        box_rect,
        3.0,
        egui::Stroke::new(
            1.0,
            if checked || partial {
                c.accent
            } else {
                c.border_strong
            },
        ),
        egui::StrokeKind::Inside,
    );
    if checked {
        ui.painter()
            .rect_filled(box_rect.shrink(3.0), 1.0, c.accent);
    } else if partial {
        ui.painter().rect_filled(
            egui::Rect::from_center_size(box_rect.center(), egui::vec2(7.0, 2.0)),
            1.0,
            c.accent,
        );
    }
    if let Some((_, caret_rect, expanded)) = &fold {
        if *expanded {
            WorkbenchIcon::ChevronDown
        } else {
            WorkbenchIcon::ChevronRight
        }
        .paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(caret_rect.right() - 4.5, rect.center().y),
                egui::vec2(9.0, 9.0),
            ),
            c.text_faint,
        );
    }
    let name_y = rect.center().y;
    let name_left = paint_kind_glyph(ui, selection_rect.left(), name_y, &label);
    // One register, as on a signal row: the value, or failing one the shape
    // and unit, takes the right column.
    let right_text = value.or((!meta.is_empty()).then_some(meta));
    paint_row_line(
        ui,
        rect,
        name_left,
        (label.name, label.identifier),
        c.text,
        right_text.map(|text| {
            (
                text,
                if value.is_some() {
                    c.text_dim
                } else {
                    c.text_faint
                },
                if value.is_some() {
                    RightText::Reading
                } else {
                    RightText::Words
                },
            )
        }),
    );
    theme::paint_focus_ring(ui, &check, check_rect);
    theme::paint_focus_ring(ui, &selection, selection_rect);
    let fold = fold.map(|(fold, caret_rect, _)| {
        theme::paint_focus_ring(ui, &fold, caret_rect);
        fold
    });
    ArtifactRowResponses {
        fold,
        selection: selection.on_hover_text(format!("Inspect {name}")),
        check: check.on_hover_text(if partial {
            format!("Some bits plotted. Plot all bits of {name}")
        } else if checked {
            format!("Deselect {name}")
        } else {
            format!("Select {name} for a batch action")
        }),
    }
}

pub(super) fn signal_row(
    ui: &mut Ui,
    id: egui::Id,
    name: &str,
    value: Option<&str>,
    color: egui::Color32,
    selected: bool,
    visible: bool,
) -> SignalRowResponses {
    let t = Tokens::get(ui.ctx());
    let row_height = SIGNAL_ROW_HEIGHT;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), row_height),
        egui::Sense::hover(),
    );
    let visibility_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 19.0, rect.center().y),
        egui::vec2(26.0, row_height),
    )
    .intersect(rect);
    let selection_rect = egui::Rect::from_min_max(
        egui::pos2(visibility_rect.right(), rect.top()),
        rect.right_bottom(),
    );
    let visibility = ui.interact(visibility_rect, id.with("visibility"), egui::Sense::click());
    visibility.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            ui.is_enabled(),
            visible,
            format!("{name} trace visibility"),
        )
    });
    let selection = ui.interact(selection_rect, id.with("selection"), egui::Sense::click());
    selection.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            name,
        )
    });
    if selected || selection.hovered() || visibility.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if selected {
                t.color.accent_dim
            } else {
                t.color.bg_hover
            },
        );
    }
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            t.color.accent,
        );
    }
    let swatch = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 19.0, rect.center().y),
        egui::vec2(12.0, 3.0),
    );
    ui.painter().rect_filled(
        swatch,
        1.0,
        if visible { color } else { t.color.text_faint },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 31.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        theme::mono(tokens::FS_0, FontWeight::Regular),
        if visible {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    if let Some(value) = value {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            value,
            theme::mono(tokens::FS_0, FontWeight::Regular),
            t.color.text_faint,
        );
    }
    theme::paint_focus_ring(ui, &visibility, visibility_rect);
    theme::paint_focus_ring(ui, &selection, selection_rect);
    let visibility = visibility.on_hover_text(if visible {
        format!("Hide {name}")
    } else {
        format!("Show {name}")
    });
    let selection = selection.on_hover_text(format!("Select {name}"));
    SignalRowResponses {
        // Expression rows carry no batch selection: the swatch is their only
        // control, so the check response mirrors it rather than inventing one.
        check: visibility.clone(),
        selection,
        visibility,
    }
}
