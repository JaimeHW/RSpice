//! What the Results inspector says about the run behind the active result:
//! which run it is and how long it took, the outputs the analysis saved, the
//! analysis's own sweep, and the solver's forced acceptances when there were
//! any. Everything that only proves where the run came from is in Run
//! details….

use egui::{Pos2, Rect, Ui};

use super::super::super::design_system::{
    panel_inset, property_row, property_row_problem, property_row_toned, property_row_whole,
    section_header,
};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Button;
use crate::workbench::documents::result_document::operational_state::{RunMark, run_state_words};
use rspice_app_workbench::workbench::docks::navigator::grouped_count;
use rspice_results::cut_short::{self, CutShort};
use rspice_results::saved_output::{SavedOutputMaterializationStatus, SavedOutputReceipt};
use rspice_results_ui::operational::{self, OperationalResponse};
use rspice_ui_kit::panels::Problem;
use rspice_ui_kit::panels::{section_block_gap, section_header_words};

/// How long the run took; while it runs, how long it has run so far, counted on as the frame is
/// drawn again.
pub(super) fn run_duration(
    ui: &Ui,
    run: &crate::state::SimulationRun,
    manifest: &rspice_results::manifest::ManifestViewModel,
) -> String {
    let duration = duration_words(run, manifest);
    if run_is_going(run) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    duration
}

fn run_is_going(run: &crate::state::SimulationRun) -> bool {
    use crate::state::SimulationRunLifecycle;
    matches!(
        run.lifecycle,
        SimulationRunLifecycle::Preparing
            | SimulationRunLifecycle::Running
            | SimulationRunLifecycle::Cancelling
    )
}

fn duration_words(
    run: &crate::state::SimulationRun,
    manifest: &rspice_results::manifest::ManifestViewModel,
) -> String {
    if run_is_going(run)
        && let Ok(now) = rspice_app_state::time_compat::checked_unix_epoch()
    {
        let elapsed = (now.as_secs_f64() - run.timestamp).max(0.0);
        return format!("{} so far", plain_duration(elapsed));
    }
    if !run.elapsed_time.is_finite() || run.elapsed_time < 0.0 {
        return manifest.elapsed_time.clone();
    }
    plain_duration(run.elapsed_time)
}

/// A span of `seconds` in the units a reader says it in: `7 ms`, `1.4 s`,
/// `12 s`, `2 min 5 s`, `1 h 2 min`. Nothing finer than a millisecond is
/// stated, and nothing finer than a tenth of a second past one second: a
/// run's own timing varies more than that from one run to the next.
fn plain_duration(seconds: f64) -> String {
    let milliseconds = (seconds * 1_000.0).round();
    if milliseconds < 1.0 {
        return "Under 1 ms".to_owned();
    }
    if milliseconds < 1_000.0 {
        return format!("{milliseconds} ms");
    }
    let tenths = (seconds * 10.0).round();
    if tenths < 100.0 {
        return format!("{:.1} s", tenths / 10.0);
    }
    let whole = seconds.round() as u64;
    let (hours, minutes, seconds) = (whole / 3_600, whole % 3_600 / 60, whole % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds} s"),
        (0, _) => format!("{minutes} min {seconds} s"),
        _ => format!("{hours} h {minutes} min"),
    }
}

/// The Run section: the run's name and duration, its state when it did not
/// complete, and the route to its details. Returns the run whose details
/// the reader asked for.
pub(super) fn result_run(
    ui: &mut Ui,
    run: &crate::state::SimulationRun,
    manifest: &rspice_results::manifest::ManifestViewModel,
    configurations: &rspice_design::configuration_set::ConfigurationSetCatalog,
    mark: Option<&RunMark>,
) -> (Option<u64>, OperationalResponse) {
    use crate::state::SimulationRunLifecycle;

    section_header(ui, "Run", None);
    property_row_whole(ui, "Dataset", &manifest.run_label);
    // The run's state, while it is not complete: the mark its row in the
    // data browser carries, else the words of a run that ended short.
    let mut asked = OperationalResponse::default();
    let problem = match run.lifecycle {
        SimulationRunLifecycle::Completed => None,
        // A run some of whose analyses completed completed itself.
        SimulationRunLifecycle::Failed if run.analyses.iter().any(|analysis| analysis.success) => {
            Some(Some(Problem::Warning))
        }
        SimulationRunLifecycle::Failed => Some(Some(Problem::Failure)),
        SimulationRunLifecycle::Aborted | SimulationRunLifecycle::Interrupted => {
            Some(Some(Problem::Warning))
        }
        _ => Some(None),
    };
    if let Some(mark) = mark {
        let row = property_row(ui, "State", "");
        let (_, value_left) =
            rspice_ui_kit::panels::property_row_control_columns(ui, row.rect.width());
        // The mark's glyph stands where a value's first letter does.
        let left = row.rect.left() + value_left - operational::OPERATIONAL_MARK_PADDING_X;
        let slot = Rect::from_min_max(
            Pos2::new(left, row.rect.top()),
            Pos2::new(left + mark.width(ui), row.rect.bottom()),
        );
        asked = mark.show_in(ui, slot, run.dataset_id);
    } else if let Some(problem) = problem {
        property_row_problem(ui, "State", &run_state_words(run), problem);
    }
    // The configuration, when it was one of the project's own: the built-in
    // default goes without saying.
    if let Some(recorded) = run
        .prepared_receipt()
        .and_then(|receipt| receipt.configuration())
        .filter(|recorded| recorded.id.is_some())
    {
        // A result from a configuration that moved since is one to look at
        // before relying on: the mark says so, the words say how.
        use crate::state::workspace::RecordedConfigurationStanding;
        let standing =
            crate::state::workspace::recorded_configuration_standing(configurations, recorded);
        property_row_problem(
            ui,
            "Configuration",
            &crate::state::workspace::recorded_configuration_words(configurations, recorded),
            (standing != RecordedConfigurationStanding::AsRun).then_some(Problem::Warning),
        );
    }
    property_row(ui, "Duration", &run_duration(ui, run, manifest));
    section_block_gap(ui);
    let details = Button::new("Run details\u{2026}")
        .show(ui)
        .clicked()
        .then_some(run.id);
    (details, asked)
}

/// The analysis's saved outputs, one row each: the output's name, then the
/// points it holds, or why it holds none. `point` names the point of the run
/// they are of, where the run solved more than one. A deferred output keeps its recipe
/// rather than its samples, and its row carries the action that evaluates it.
/// `cut_short` says where the run ended before the analysis did, which leaves
/// a number that reads on past there undecided.
/// Returns what the reader asked for.
///
/// The output being computed says so and offers to stop; the others wait
/// for it.
pub(super) fn saved_outputs(
    ui: &mut Ui,
    receipts: &[SavedOutputReceipt],
    cut_short: Option<&CutShort>,
    point: Option<&str>,
    computing: Computing,
) -> Option<OutputAsk> {
    if receipts.is_empty() {
        return None;
    }
    section_header_words(ui, "Saved outputs", point);
    let mut requested = None;
    for (index, receipt) in receipts.iter().enumerate() {
        let (status, detail) = saved_output_status(&receipt.status, receipt.scalar_display_unit());
        let here = computing.here == Some(index);
        let status = if here {
            // The job ends between frames; look for it again shortly.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
            "Computing\u{2026}".to_owned()
        } else {
            status
        };
        let open = cut_short.filter(|cut| {
            receipt.value().is_some() && cut.leaves_output_open(&receipt.source_expression, true)
        });
        let (row, detail) = match open {
            Some(cut) => (
                property_row_toned(
                    ui,
                    &receipt.name,
                    &cut_short::undecided(&status),
                    Tokens::get(ui.ctx()).color.warn,
                ),
                Some(cut_short::note(&cut.reason())),
            ),
            None => (property_row(ui, &receipt.name, &status), detail),
        };
        let row = match detail {
            Some(detail) => row.on_hover_text(detail),
            None => row,
        };
        if receipt.status != SavedOutputMaterializationStatus::Deferred {
            continue;
        }
        let (label, hover) = if here {
            ("Cancel", "Stop computing this output.")
        } else {
            ("Compute", "Evaluate this output from the run's data.")
        };
        if output_action(
            ui,
            row.rect,
            &receipt.name,
            label,
            hover,
            here || !computing.busy,
        ) {
            requested = Some(if here {
                OutputAsk::Cancel
            } else {
                OutputAsk::Compute(index)
            });
        }
    }
    requested
}

/// Which outputs are being computed: whether any is, and which row of the
/// analysis shown.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Computing {
    pub(super) busy: bool,
    pub(super) here: Option<usize>,
}

/// What a press on an output's row asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutputAsk {
    Compute(usize),
    Cancel,
}

/// What a saved output holds, and the reason behind a status that holds no
/// points.
fn saved_output_status(
    status: &SavedOutputMaterializationStatus,
    scalar_unit: Option<&str>,
) -> (String, Option<String>) {
    let points = |count: u64| match count {
        1 => "1 point".to_owned(),
        count => format!(
            "{} points",
            grouped_count(usize::try_from(count).unwrap_or(usize::MAX))
        ),
    };
    match status {
        SavedOutputMaterializationStatus::Materialized {
            value: Some(value), ..
        } => (
            rspice_results::verification::format_value(value.value(), scalar_unit.unwrap_or("")),
            None,
        ),
        SavedOutputMaterializationStatus::Materialized { sample_count, .. } => {
            (points(*sample_count), None)
        }
        SavedOutputMaterializationStatus::MaterializedDcFamily { members } => (
            points(members.iter().fold(0_u64, |total, member| {
                total.saturating_add(member.sample_count)
            })),
            Some(format!(
                "Evaluated for each of the sweep's {} DC members.",
                members.len()
            )),
        ),
        SavedOutputMaterializationStatus::Evaluated { value } => (
            rspice_results::verification::format_value(value.value(), scalar_unit.unwrap_or("")),
            Some("The expression reads one number, so nothing is drawn for it.".to_owned()),
        ),
        SavedOutputMaterializationStatus::Deferred => (
            "Not computed".to_owned(),
            Some(
                "The run kept the expression, not its samples. Compute evaluates it against \
                 this run's data."
                    .to_owned(),
            ),
        ),
        SavedOutputMaterializationStatus::Unavailable { reason } => {
            ("Unavailable".to_owned(), Some(reason.clone()))
        }
    }
}

/// A deferred output's button, right-aligned in the value column of the row
/// it acts on. Returns whether it was pressed.
fn output_action(
    ui: &mut Ui,
    row: Rect,
    name: &str,
    label: &str,
    hover: &str,
    enabled: bool,
) -> bool {
    let accessible = format!("{label} {name}");
    let button = Button::new(label)
        .compact()
        .ghost()
        .enabled(enabled)
        .accessible_label(&accessible);
    let width = button.measured_width(ui);
    let right = row.right() - panel_inset(ui);
    let slot = Rect::from_min_max(
        Pos2::new(right - width, row.top()),
        Pos2::new(right, row.bottom()),
    );
    let clicked = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(slot)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                button
                    .show(ui)
                    .on_hover_text(hover)
                    .on_disabled_hover_text("Another output is being computed.")
                    .clicked()
            },
        )
        .inner;
    // Placing the action left the cursor under it; the row ends at its own
    // bottom.
    let _ = ui.advance_cursor_after_rect(row);
    clicked
}

/// A DC sweep's sources, one row each in the order the `.dc` card names
/// them, with the points each was swept over; the first also says which way
/// it was swept. A single sweep's one source goes unnumbered.
pub(super) fn result_dc_sweep(ui: &mut Ui, analysis: &crate::state::AnalysisResult) {
    use crate::state::{AnalysisResultPayload, AnalysisType, DcSweepFamily};
    if analysis.analysis_type != AnalysisType::DcSweep || !analysis.success {
        return;
    }
    let Some(AnalysisResultPayload::DcSweep { evidence }) = &analysis.result_payload else {
        return;
    };
    section_header(ui, "DC sweep", None);
    let points = |count: usize| {
        if count == 1 {
            "1 point".to_owned()
        } else {
            format!("{} points", grouped_count(count))
        }
    };
    // Every member of the sweep shares the first source's axis.
    let first = std::iter::once(evidence.source.clone())
        .chain(
            analysis
                .waveforms
                .first()
                .map(|waveform| points(waveform.x.len())),
        )
        .chain(std::iter::once(evidence.direction.label().to_lowercase()))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    match &evidence.family {
        DcSweepFamily::Nested { axes } => {
            property_row(ui, "Source 1", &first);
            for (index, axis) in axes.iter().enumerate() {
                property_row(
                    ui,
                    &format!("Source {}", index + 2),
                    &format!("{} \u{b7} {}", axis.source, points(axis.values.len())),
                );
            }
        }
        DcSweepFamily::Single => {
            property_row(ui, "Source", &first);
        }
        DcSweepFamily::Retraced => {
            property_row(ui, "Source", &first);
            property_row(ui, "Sweep family", "Forward and reverse continuation");
        }
    }
}

/// The points the solver accepted past its truncation-error criterion, when
/// there were any. A run that forced none has nothing to say here; the full
/// statistics are in Run details….
pub(super) fn result_convergence(ui: &mut Ui, analysis: &crate::state::AnalysisResult) {
    let Some(quality) = analysis.convergence.as_deref() else {
        return;
    };
    let forced = forced_lte_acceptances(quality);
    if forced == 0 {
        return;
    }
    section_header(ui, "Transient convergence", None);
    property_row(ui, "LTE acceptances", &format!("{forced} forced"))
        .on_hover_text("LTE is local truncation error.");
}

/// Every point any phase of the run accepted past its LTE criterion: the
/// source transient's and, for a periodic run, its initialization's.
pub(super) fn forced_lte_acceptances(
    quality: &rspice_results::convergence_quality::TransientConvergenceEvidence,
) -> u64 {
    quality.transient.force_accepted_points
        + quality.initialization.as_ref().map_or(0, |initialization| {
            initialization.report.force_accepted_points
        })
}

#[cfg(test)]
mod duration_tests {
    use super::*;
    use crate::state::{SimulationRun, SimulationRunLifecycle};
    use rspice_app_state::time_compat::with_unix_epoch;
    use rspice_results::manifest::ManifestViewModel;
    use std::time::Duration;

    #[test]
    fn a_running_runs_duration_counts_on_until_it_ends() {
        let mut run = SimulationRun::new(1);
        run.timestamp = 1_000.0;
        run.lifecycle = SimulationRunLifecycle::Running;
        let manifest = ManifestViewModel::from_run(&run, |analysis| analysis.is_live_partial());
        let at = |seconds: f64| {
            with_unix_epoch(Ok(Duration::from_secs_f64(seconds)), || {
                duration_words(&run, &manifest)
            })
        };
        assert_eq!(at(1_002.5), "2.5 s so far");
        assert_eq!(at(1_007.0), "7.0 s so far");

        run.lifecycle = SimulationRunLifecycle::Completed;
        run.elapsed_time = 7.4;
        let manifest = ManifestViewModel::from_run(&run, |analysis| analysis.is_live_partial());
        assert_eq!(
            with_unix_epoch(Ok(Duration::from_secs(2_000)), || duration_words(
                &run, &manifest
            )),
            "7.4 s",
            "a finished run states the time it took"
        );
    }

    #[test]
    fn a_duration_reads_in_plain_units_without_noise_below_them() {
        for (seconds, words) in [
            (0.000_4, "Under 1 ms"),
            (0.007_3, "7 ms"),
            (0.012_4, "12 ms"),
            (0.999_6, "1.0 s"),
            (1.43, "1.4 s"),
            (12.4, "12 s"),
            (125.0, "2 min 5 s"),
            (3_725.0, "1 h 2 min"),
        ] {
            assert_eq!(plain_duration(seconds), words, "{seconds} s");
        }
    }
}
