//! A run's results store as the controller reports it: a transient its volume or its plan's
//! storage budget stopped keeps its rows and says where it stopped, a stored column a waveform could not read is a finding of the
//! run that wrote it, and a stored run saved with its project keeps its segment beside the file
//! and reopens with the same samples.

use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticLevel;
use rspice_app_state::workbench::app_state::diagnostic_store::run_notices::{
    COLUMN_UNREADABLE_CODE, STORAGE_BUDGET_CODE, STORAGE_FULL_CODE,
};
use rspice_results::waveform::ColumnReadFailure;
use rspice_simulation::results::{
    SampledWaveform, StorageBudgetReached, TransientStoreReceipt, TransientStoreStop,
};

use super::*;
use crate::simulation::controller::test_host::RunTestHost;

const SEGMENT: &str = "/tmp/rspice-results/7-1-0/0.rsr";

/// A run of one transient, running, with the controller bound to it as a prepared task.
fn running(controller: &mut SimulationController) -> (RunTestHost, u64) {
    let mut state = RunTestHost::default();
    let run_sequence = state.model.simulation.start_run().id;
    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence_mut(run_sequence)
        .expect("the test run is retained");
    run.mark_running()
        .expect("the test run enters running state");
    state.model.simulation.execution.active_execution = run.execution_identity();
    controller.current_run_id = Some(run_sequence);
    controller.current_analysis_label = Some("Transient".to_owned());
    controller.current_provenance = Some(
        AnalysisResultProvenance::new(
            crate::product::AnalysisInstanceId::new(),
            crate::product::ObjectRevision::INITIAL,
            crate::product::ContentDigest::from_bytes([0x5b; 32]),
            Vec::new(),
        )
        .expect("synthetic prepared-task provenance is valid"),
    );
    controller.current_analysis_idx = 1;
    controller.total_analyses = 1;
    (state, run_sequence)
}

/// A transient that wrote three rows to its store, stopped as `stopped` says.
fn stored_transient(stopped: Option<TransientStoreStop>) -> crate::simulation::SimulationResult {
    let mut waveforms = std::collections::HashMap::new();
    waveforms.insert(
        "V(out)".to_owned(),
        SampledWaveform {
            name: "V(out)".to_owned(),
            x_values: Vec::new().into(),
            y_values: vec![0.0, 0.5, 1.0].into(),
            y_unit: "V".to_owned(),
            is_complex: false,
            y_imag: None,
        },
    );
    crate::simulation::SimulationResult::Transient {
        spectra: Vec::new(),
        checks: Default::default(),
        hdl_output: Default::default(),
        module_variables: Vec::new(),
        time: vec![0.0, 1.0e-3, 2.31e-3].into(),
        waveforms,
        measurements: Vec::new(),
        periodic_state: None,
        convergence: Default::default(),
        events: Default::default(),
        store: Some(TransientStoreReceipt {
            path: SEGMENT.into(),
            rows: 3,
            bytes: 4096,
            digest: None,
            stopped,
        }),
    }
}

#[test]
fn a_transient_its_results_storage_stopped_keeps_its_rows_and_says_where_it_stopped() {
    let mut controller = SimulationController::new();
    let (mut state, run_sequence) = running(&mut controller);
    let export_io = super::super::test_execution::MockExportWorkflowIo::default();
    let stop = TransientStoreStop {
        at: Some(2.31e-3),
        free: Some(84 * 1024 * 1024),
        budget: None,
    };

    controller.accept_completion(&mut state, &export_io, Ok(stored_transient(Some(stop))));

    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .expect("the run is kept");
    // The rows it kept are its result, drawn as any other.
    assert_eq!(
        run.lifecycle,
        crate::state::SimulationRunLifecycle::Completed
    );
    assert!(run.analyses[0].success && run.analyses[0].has_data());
    let stop = run.results_storage_stop().expect("the run says it stopped");
    assert_eq!(
        (stop.at, stop.rows, stop.bytes, stop.folder.as_str()),
        (Some(2.31e-3), 3, 4096, "/tmp/rspice-results/7-1-0")
    );
    let message = "Stopped at t = 2.31ms: the volume holding /tmp/rspice-results/7-1-0 filled; \
                   3 points kept (4 KiB), 84 MiB free";
    let logged: Vec<_> = run
        .log
        .lines()
        .iter()
        .filter(|line| line.severity == LogSeverity::Error)
        .map(|line| line.message.as_str())
        .collect();
    assert_eq!(logged, [format!("Transient: {message}")]);
    assert_eq!(
        state.model.simulation.execution.status,
        "Stopped: results storage full"
    );

    let records = state.model.diagnostics.published_run_records(run_sequence);
    let full: Vec<_> = records
        .iter()
        .filter(|record| record.canonical.code.as_ref() == STORAGE_FULL_CODE)
        .map(|record| (record.level, record.message.as_str()))
        .collect();
    assert_eq!(full, [(DiagnosticLevel::Error, message)]);
}

/// The plan's storage budget stops a run by name, beside a full volume: its rows stand as its
/// result, and the run's log, its finding and the status bar say the budget, not the volume.
#[test]
fn a_transient_its_plans_storage_budget_stopped_says_the_budget() {
    let mut controller = SimulationController::new();
    let (mut state, run_sequence) = running(&mut controller);
    let export_io = super::super::test_execution::MockExportWorkflowIo::default();
    let stop = TransientStoreStop {
        at: Some(2.31e-3),
        free: Some(84 * 1024 * 1024),
        budget: Some(StorageBudgetReached {
            budget: 1024 * 1024,
            written: 1000 * 1024,
        }),
    };

    controller.accept_completion(&mut state, &export_io, Ok(stored_transient(Some(stop))));

    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .expect("the run is kept");
    assert!(run.analyses[0].success && run.analyses[0].has_data());
    let message = "Stopped at t = 2.31ms: results reached the run's 1 MiB storage limit; \
                   1000 KiB written";
    let logged: Vec<_> = run
        .log
        .lines()
        .iter()
        .filter(|line| line.severity == LogSeverity::Error)
        .map(|line| line.message.as_str())
        .collect();
    assert_eq!(logged, [format!("Transient: {message}")]);
    assert_eq!(
        state.model.simulation.execution.status,
        "Stopped: storage limit reached"
    );
    let records = state.model.diagnostics.published_run_records(run_sequence);
    let codes: Vec<_> = records
        .iter()
        .filter(|record| {
            record
                .canonical
                .code
                .as_ref()
                .starts_with("RUN-RESULTS-STORAGE")
        })
        .map(|record| (record.canonical.code.as_ref(), record.message.as_str()))
        .collect();
    assert_eq!(codes, [(STORAGE_BUDGET_CODE, message)]);
}

#[test]
fn a_transient_its_store_kept_whole_says_nothing_of_its_store() {
    let mut controller = SimulationController::new();
    let (mut state, run_sequence) = running(&mut controller);
    let export_io = super::super::test_execution::MockExportWorkflowIo::default();

    controller.accept_completion(&mut state, &export_io, Ok(stored_transient(None)));

    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .expect("the run is kept");
    assert!(run.results_storage_stop().is_none());
    assert_eq!(run.log.count(LogSeverity::Error), 0);
    assert_eq!(state.model.simulation.execution.status, "Complete");
    assert!(
        state
            .model
            .diagnostics
            .published_run_records(run_sequence)
            .is_empty()
    );
}

/// A column of the run's store at `SEGMENT` whose rows cannot be read.
struct Damaged {
    name: &'static str,
    /// Whether the store was found damaged whole, so it refuses every read.
    whole: bool,
}

impl rspice_results::waveform::ColumnSource for Damaged {
    fn name(&self) -> &str {
        self.name
    }

    fn store(&self) -> String {
        SEGMENT.to_owned()
    }

    fn rows(&self) -> u64 {
        3
    }

    fn read(&self, _first: u64, out: &mut [f64]) -> Result<(), String> {
        if out.is_empty() && !self.whole {
            return Ok(());
        }
        Err("chunk 4's checksum does not match".to_owned())
    }
}

/// Stored samples that cannot be read are one finding of their run, whatever of its store is
/// asked for, and the notice names the run and the signal as the reader knows them and sends
/// the reader to Problems only for what stands there.
#[test]
fn stored_samples_that_cannot_be_read_are_one_finding_of_the_run_they_are_of() {
    let mut controller = SimulationController::new();
    let (mut state, run_sequence) = running(&mut controller);
    let export_io = super::super::test_execution::MockExportWorkflowIo::default();
    controller.accept_completion(&mut state, &export_io, Ok(stored_transient(None)));
    let damaged = |name, whole| {
        rspice_results::waveform::WaveformValues::stored(
            std::sync::Arc::new(Damaged { name, whole }),
            rspice_results::waveform::StoredWindow {
                first: 0,
                rows: 3,
                lead: rspice_results::waveform::WindowLead::None,
            },
        )
        .expect("the window fits the column")
    };
    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence_mut(run_sequence)
        .expect("the run is kept");
    let waveform = &mut run.data.analyses[0].data.waveforms[0].data;
    waveform.x = damaged("column 0 of a results store", false);
    waveform.y = damaged("column 1 of a results store", false);
    let (x, y) = (waveform.x.clone(), waveform.y.clone());
    let unreadable = |state: &RunTestHost| {
        state
            .model
            .diagnostics
            .published_run_records(run_sequence)
            .iter()
            .filter(|record| record.canonical.code.as_ref() == COLUMN_UNREADABLE_CODE)
            .map(|record| {
                (
                    record.level,
                    record.subject.object.clone(),
                    record.message.clone(),
                )
            })
            .collect::<Vec<_>>()
    };

    let of_signal = y.read_range(0..3).expect_err("the store is damaged");
    SimulationController::report_column_failures(&mut state, &[of_signal]);
    assert_eq!(
        unreadable(&state),
        [(
            DiagnosticLevel::Error,
            "V(out)".to_owned(),
            "The stored samples of V(out) could not be read, so its curve shows a gap: \
             chunk 4's checksum does not match"
                .to_owned()
        )]
    );
    assert_eq!(
        state.warnings.last().map(String::as_str),
        Some("The stored samples of V(out) in Run 1 could not be read. Problems says why.")
    );

    let of_axis = x.read_range(0..3).expect_err("the store is damaged");
    SimulationController::report_column_failures(&mut state, &[of_axis]);
    assert_eq!(
        unreadable(&state),
        [(
            DiagnosticLevel::Error,
            "Transient".to_owned(),
            "The stored x axis of Transient could not be read, so its curves show nothing: \
             chunk 4's checksum does not match"
                .to_owned()
        )]
    );
    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .expect("the run is kept");
    assert_eq!(run.log.count(LogSeverity::Error), 2);

    // A run whose whole store is damaged had its notice when that was found.
    let noticed = state.warnings.len();
    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence_mut(run_sequence)
        .expect("the run is kept");
    let waveform = &mut run.data.analyses[0].data.waveforms[0].data;
    waveform.y = damaged("column 1 of a results store", true);
    let of_store = waveform
        .y
        .read_range(0..3)
        .expect_err("the store is damaged");
    SimulationController::report_column_failures(&mut state, &[of_store]);
    assert_eq!(unreadable(&state).len(), 1);
    assert_eq!(state.warnings.len(), noticed, "no second notice");

    // A store no kept run reads is said in the session's log alone.
    SimulationController::report_column_failures(
        &mut state,
        &[ColumnReadFailure {
            column: "V(out)".to_owned(),
            store: "/tmp/rspice-results/7-1-0/9.rsr".to_owned(),
            cause: "chunk 4's checksum does not match".to_owned(),
        }],
    );
    assert!(state.model.log_buffer.entries().any(|entry| entry.message
        == "Results: the stored samples of 'V(out)' could not be read from \
            /tmp/rspice-results/7-1-0/9.rsr: chunk 4's checksum does not match"));
    assert_eq!(
        state.warnings.last().map(String::as_str),
        Some("Some stored samples could not be read. The Console says why.")
    );
}

#[test]
fn a_stored_run_saved_with_its_project_keeps_its_segment_and_reopens_to_draw() {
    let deck = "stored run saved with its project
V1 in 0 PULSE(0 1 0 1u 1u 50u 100u)
R1 in out 1k
C1 out 0 10n
.tran 0.1u 300u
.end
";
    let state: RunTestHost = super::super::test_execution::run_manual_batch_session(deck);
    let simulation = &state.model.simulation;
    let analysis = &simulation.retained.runs[0].analyses[0];
    assert!(
        analysis
            .waveforms
            .iter()
            .all(|waveform| waveform.x.is_stored() && waveform.y.is_stored()),
        "the desktop route keeps the run's samples in its store"
    );

    // Saved, the project names the run's segment, kept beside its file, and holds none of its
    // samples.
    let results = crate::io::capture_simulation_results(simulation);
    let root = std::env::temp_dir().join(format!("rspice-stored-run-saved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let file = root.join("saved.rspiceproj");
    rspice_app_services::io::result_segments::keep_segments_now(results.stored_segments(), &file)
        .expect("the run's segment is kept beside the project");
    let segments = results.stored_segments();
    assert_eq!(segments.len(), 1, "one transient, one segment");
    let saved = serde_json::to_string(&results).expect("the project's results serialize");
    assert!(saved.contains(&segments[0].digest.to_string()));
    // No array in it is as long as the run.
    fn longest_array(value: &serde_json::Value) -> usize {
        match value {
            serde_json::Value::Array(items) => items
                .iter()
                .map(longest_array)
                .max()
                .unwrap_or(0)
                .max(items.len()),
            serde_json::Value::Object(fields) => {
                fields.values().map(longest_array).max().unwrap_or(0)
            }
            _ => 0,
        }
    }
    let samples = analysis.waveforms[0].y.len();
    let longest = longest_array(&serde_json::from_str(&saved).unwrap());
    assert!(
        longest < samples,
        "an array of {longest} in a run of {samples}"
    );

    rspice_results::store_reader::keep_segments_in(
        &rspice_formats::project_results::segment_folder(&file),
    );
    let reopened = crate::io::simulation_state_from_results(
        serde_json::from_str(&saved).expect("the project's results parse"),
    )
    .expect("the project's results restore");

    let back = &reopened.retained.runs[0].analyses[0];
    assert!(back.success);
    let names = |analysis: &crate::state::AnalysisResult| {
        analysis
            .waveforms
            .iter()
            .map(|waveform| waveform.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(back), names(analysis));
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    for (before, after) in analysis.waveforms.iter().zip(&back.waveforms) {
        assert!(
            after.y.is_stored(),
            "{} reopens from its kept segment",
            after.name
        );
        assert_eq!(
            bits(&after.x.read_whole().unwrap()),
            bits(&before.x.read_whole().unwrap()),
            "{}",
            after.name
        );
        assert_eq!(
            bits(&after.y.read_whole().unwrap()),
            bits(&before.y.read_whole().unwrap()),
            "{}",
            after.name
        );
    }

    // The reopened run draws: with every signal ticked, its strip carries
    // every trace with every sample.
    let ticks: std::collections::HashMap<_, _> = reopened
        .display_runs()
        .first()
        .map(|run| {
            let analysis = &run.analyses[0];
            let key = rspice_results::result_presentation::AnalysisPresentationKey::new(
                run.dataset_id,
                analysis,
            );
            analysis
                .waveforms
                .iter()
                .map(|waveform| {
                    (
                        rspice_results::result_presentation::SourceWaveformPresentationKey::new(
                            key,
                            waveform.name.clone(),
                        ),
                        true,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let models = rspice_results_ui::waves::build_models(
        &reopened.display_runs(),
        &mut rspice_results_ui::derived::DerivedSeries::default(),
        &rspice_ui_kit::tokens::Tokens::default(),
        rspice_results_ui::waves::ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &Default::default(),
            waveform_visibility: &ticks,
            signals: None,
        },
        |_| None,
    );
    let drawn: Vec<_> = models[0]
        .traces
        .iter()
        .map(|trace| (trace.source_waveform_name.clone(), trace.y.len()))
        .collect();
    let expected: Vec<_> = analysis
        .waveforms
        .iter()
        .map(|waveform| (waveform.name.clone(), waveform.y.len()))
        .collect();
    assert_eq!(drawn, expected);
    drop((reopened, models));
    let _ = std::fs::remove_dir_all(&root);
}

/// The longest array anywhere in `value`.
fn longest_json_array(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Array(items) => items
            .iter()
            .map(longest_json_array)
            .max()
            .unwrap_or(0)
            .max(items.len()),
        serde_json::Value::Object(fields) => {
            fields.values().map(longest_json_array).max().unwrap_or(0)
        }
        _ => 0,
    }
}

fn sample_bits(values: &rspice_results::waveform::WaveformValues) -> Vec<u64> {
    values.samples(..).map(f64::to_bits).collect()
}

/// Run `deck`, save its run with a project named `name`, and reopen it: every analysis keeps its
/// samples in a results store, the saved results hold none of them, and every sample reopens
/// bit for bit from the segments kept beside the file. Returns the analysis types solved.
fn saves_by_reference_and_reopens(deck: &str, name: &str) -> Vec<AnalysisType> {
    let state: RunTestHost = super::super::test_execution::run_manual_batch_session(deck);
    host_saves_by_reference_and_reopens(&state, name)
}

/// The run `state` holds saves by reference and reopens with every sample equal; the kinds of
/// analysis it solved.
fn host_saves_by_reference_and_reopens(state: &RunTestHost, name: &str) -> Vec<AnalysisType> {
    let simulation = &state.model.simulation;
    let run = &simulation.retained.runs[0];
    assert!(!run.analyses.is_empty(), "the deck solved nothing");
    for analysis in &run.analyses {
        assert!(
            analysis.success,
            "{}: {:?}",
            analysis.label, analysis.error_message
        );
        for waveform in &analysis.waveforms {
            let complex = waveform
                .complex
                .iter()
                .flat_map(|complex| [&complex.real, &complex.imag]);
            assert!(
                [&waveform.x, &waveform.y]
                    .into_iter()
                    .chain(complex)
                    .all(|values| values.is_stored()),
                "{} of {} is kept in the results store",
                waveform.name,
                analysis.label
            );
        }
    }

    let results = crate::io::capture_simulation_results(simulation);
    let root = std::env::temp_dir().join(format!("rspice-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let file = root.join(format!("{name}.rspiceproj"));
    rspice_app_services::io::result_segments::keep_segments_now(results.stored_segments(), &file)
        .expect("the run's segments are kept beside the project");
    let saved = serde_json::to_string(&results).expect("the project's results serialize");
    let samples = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .map(|waveform| waveform.y.len())
        .max()
        .unwrap_or(0);
    assert!(samples > 8, "the deck's run is long enough to tell");
    let longest = longest_json_array(&serde_json::from_str(&saved).unwrap());
    assert!(
        longest < samples,
        "the saved results hold an array of {longest} in a run of {samples}"
    );

    rspice_results::store_reader::keep_segments_in(
        &rspice_formats::project_results::segment_folder(&file),
    );
    let reopened = crate::io::simulation_state_from_results(
        serde_json::from_str(&saved).expect("the project's results parse"),
    )
    .expect("the project's results restore");
    let back = &reopened.retained.runs[0];
    assert_eq!(back.analyses.len(), run.analyses.len());
    for (before, after) in run.analyses.iter().zip(&back.analyses) {
        assert_eq!(after.waveforms.len(), before.waveforms.len());
        for (left, right) in before.waveforms.iter().zip(&after.waveforms) {
            assert_eq!(right.name, left.name);
            assert!(
                right.y.is_stored(),
                "{} reopens from its segment",
                right.name
            );
            assert_eq!(
                sample_bits(&right.x),
                sample_bits(&left.x),
                "{}",
                right.name
            );
            assert_eq!(
                sample_bits(&right.y),
                sample_bits(&left.y),
                "{}",
                right.name
            );
            assert_eq!(
                right
                    .complex
                    .as_ref()
                    .map(|c| (sample_bits(&c.real), sample_bits(&c.imag))),
                left.complex
                    .as_ref()
                    .map(|c| (sample_bits(&c.real), sample_bits(&c.imag))),
                "{}",
                right.name
            );
        }
    }
    let solved = run
        .analyses
        .iter()
        .map(|analysis| analysis.analysis_type)
        .collect();
    drop(reopened);
    let _ = std::fs::remove_dir_all(&root);
    solved
}

#[test]
fn an_ac_sweep_saves_by_reference_and_reopens_with_every_sample() {
    let solved = saves_by_reference_and_reopens(
        "ac sweep saved by reference
V1 in 0 DC 0 AC 1
R1 in out 1k
C1 out 0 10n
.ac dec 20 10 1meg
.end
",
        "ac-by-reference",
    );
    assert_eq!(solved, [AnalysisType::Ac]);
}

#[test]
fn a_noise_run_saves_by_reference_and_reopens_with_every_sample() {
    let solved = saves_by_reference_and_reopens(
        "noise run saved by reference
V1 in 0 DC 0 AC 1
R1 in out 1k
R2 out 0 1k
C1 out 0 10n
.noise V(out) V1 dec 20 10 1meg
.end
",
        "noise-by-reference",
    );
    assert_eq!(solved, [AnalysisType::Noise]);
}

#[test]
fn a_dc_sweep_that_runs_down_saves_by_reference_and_reopens_with_every_sample() {
    let solved = saves_by_reference_and_reopens(
        "descending dc sweep saved by reference
V1 in 0 DC 0
R1 in out 1k
R2 out 0 2k
.dc V1 5 -5 -0.25
.end
",
        "dc-down-by-reference",
    );
    assert_eq!(solved, [AnalysisType::DcSweep]);
}

#[test]
fn a_transient_with_fft_cards_saves_by_reference_and_reopens_with_every_sample() {
    let solved = saves_by_reference_and_reopens(
        "fft deck saved by reference
V1 in 0 SIN(0 1 1k)
R1 in out 1k
C1 out 0 10n
.tran 10u 4m
.fft V(out) start=0 stop=4m np=1024
.end
",
        "fft-by-reference",
    );
    assert!(solved.contains(&AnalysisType::Transient), "{solved:?}");
}

/// A transient the plan checkpoints is solved in memory, not streamed into a segment; its
/// samples still go into the results store when it is retained, and its checkpoint image stays
/// in the run record.
#[test]
fn a_checkpointed_transient_saves_by_reference_and_reopens_with_every_sample() {
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_simulation_contract::tran_checkpoint::TranCheckpointDraft;
    let mut state = super::super::test_execution::parameterized_divider();
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    let (id, _) = plan.insert(AnalysisKind::Transient).unwrap();
    plan.edit(id, |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!()
        };
        draft.stop = "40n".into();
        draft.step = "1n".into();
        draft.max_step = "1n".into();
        draft.checkpoint = Some(TranCheckpointDraft {
            interval: Some("15n".into()),
            resume: vec![],
        });
    })
    .unwrap();
    let state = super::super::test_execution::run_generated_batches(state, 1);
    let run = &state.model.simulation.retained.runs[0];
    assert!(
        run.analyses
            .iter()
            .any(|analysis| analysis.transient_checkpoint.is_some()),
        "the transient was checkpointed"
    );
    let solved = host_saves_by_reference_and_reopens(&state, "checkpointed-by-reference");
    assert!(solved.contains(&AnalysisType::Transient), "{solved:?}");
}

/// Each member of a stepped run is an analysis of the run with its own segment, the run record
/// naming each member's step values; saved, it names every member's segment and reopens with
/// every sample.
#[test]
fn a_stepped_run_keeps_one_segment_per_member_and_reopens_with_every_sample() {
    let state: RunTestHost = super::super::test_execution::run_manual_batch_session(
        "rc low-pass family saved by reference
.param c=1n
V1 in 0 AC 1
R1 in out 1k
C1 out 0 {c}
.step param c list 1n 10n 100n
.ac dec 20 1 1meg
.end
",
    );
    let run = &state.model.simulation.retained.runs[0];
    let segments: Vec<[u8; 32]> = run
        .analyses
        .iter()
        .map(|member| {
            let mut digests: Vec<[u8; 32]> = member
                .waveforms
                .iter()
                .filter_map(|waveform| waveform.y.stored_window())
                .filter_map(|(source, _)| source.identity())
                .map(|(digest, _)| digest)
                .collect();
            digests.dedup();
            assert_eq!(digests.len(), 1, "{} is one segment", member.label);
            digests[0]
        })
        .collect();
    assert_eq!(segments.len(), 3, "one analysis per member");
    assert!(
        segments[0] != segments[1] && segments[1] != segments[2] && segments[0] != segments[2],
        "each member has a segment of its own"
    );
    let solved = host_saves_by_reference_and_reopens(&state, "stepped-by-reference");
    assert_eq!(solved, [AnalysisType::Ac; 3]);
}

#[test]
fn a_reopened_run_reads_one_time_axis_for_ten_signals() {
    let mut deck = String::from("ten node ladder\nV1 n0 0 PULSE(0 1 0 1u 1u 50u 100u)\n");
    for node in 1..=10 {
        deck.push_str(&format!(
            "R{node} n{} n{node} 1k\nC{node} n{node} 0 1n\n",
            node - 1
        ));
    }
    deck.push_str(".tran 0.1u 200u\n.end\n");
    let state: RunTestHost = super::super::test_execution::run_manual_batch_session(&deck);
    let simulation = &state.model.simulation;
    let results = crate::io::capture_simulation_results(simulation);
    let root = std::env::temp_dir().join(format!("rspice-one-axis-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let file = root.join("ladder.rspiceproj");
    rspice_app_services::io::result_segments::keep_segments_now(results.stored_segments(), &file)
        .expect("the run's segment is kept beside the project");
    let saved = serde_json::to_string(&results).expect("the project's results serialize");
    rspice_results::store_reader::keep_segments_in(
        &rspice_formats::project_results::segment_folder(&file),
    );
    let reopened = crate::io::simulation_state_from_results(
        serde_json::from_str(&saved).expect("the project's results parse"),
    )
    .expect("the project's results restore");

    let waveforms = &reopened.retained.runs[0].analyses[0].waveforms;
    let nodes: Vec<_> = waveforms
        .iter()
        .filter(|waveform| waveform.name.starts_with('N'))
        .collect();
    assert!(
        nodes.len() >= 10,
        "{:?}",
        waveforms.iter().map(|w| &w.name).collect::<Vec<_>>()
    );
    let before = rspice_results::waveform::column_work::ColumnWork::read();
    let rows: usize = nodes.iter().map(|waveform| waveform.x.len()).sum();
    let work = before.since();
    assert_eq!(rows, nodes.len() * nodes[0].x.len());
    assert_eq!(
        work.stored_reads, 0,
        "counting a stored axis reads none of it"
    );
    assert!(
        nodes
            .iter()
            .all(|waveform| rspice_results::waveform::WaveformValues::ptr_eq(
                &waveform.x,
                &nodes[0].x
            )),
        "every signal reads one axis"
    );
    drop(reopened);
    let _ = std::fs::remove_dir_all(&root);
}
