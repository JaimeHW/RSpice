//! A transient that stops at steady state and writes WAV files, on the
//! running application: the form's fields stated in the Netlist band as the
//! cards LTspice reads, a WAV row the run cannot write refused before Run in
//! words, and a run that writes its file beside the design and says in its
//! log what it found and what it wrote.

use super::pipeline::edit_the_transient;
use super::setup_page::Page;
use super::startup::{design_folder, ran, rc};
use super::*;
use rspice_simulation_contract::drafts::TranWaveFile;

/// The RC lowpass driven by a 1 kHz square wave, R1 1k and C1 159n: its time
/// constant is a sixth of the period, so it repeats itself within a few
/// periods. Its transient runs 20 ms.
fn driven_rc() -> RSpiceApp {
    let mut app = rc();
    let drive = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == "VIN")
        .expect("the drive");
    drive.value = "PULSE(0 1 0 1n 1n 500u 1m)".to_owned();
    app.state.sync_active_schematic_to_workspace();
    edit_the_transient(&mut app.state, |draft| {
        draft.stop = "20m".to_owned();
        draft.step = "5u".to_owned();
        draft.max_step = "5u".to_owned();
    });
    app
}

/// A WAV file of `signals`, 16 bits at 44.1 kHz.
fn wav(file: &str, signals: &[&str]) -> TranWaveFile {
    TranWaveFile {
        signals: signals.iter().map(|&signal| signal.to_owned()).collect(),
        ..TranWaveFile::named(file)
    }
}

/// The lines of every kept run's log, with how severe each is.
fn logged(app: &RSpiceApp) -> Vec<(rspice_vocabulary::diagnostics::LogSeverity, String)> {
    app.state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .flat_map(|run| {
            run.log
                .lines()
                .iter()
                .map(|line| (line.severity, line.message.clone()))
        })
        .collect()
}

/// Stop at steady state, switched on in the transient's form, writes
/// `steady nodiscard` on its card: a new analysis keeps its start-up. Keep
/// start-up switched off drops `nodiscard`, and the settings typed under it
/// are an `.options` card under the `.tran`, with each WAV file's `.wave`
/// card, in the Netlist band as the deck has them.
#[test]
fn the_transients_steady_state_fields_and_wav_files_reach_the_netlist() {
    let mut app = driven_rc();
    edit_the_transient(&mut app.state, |draft| {
        draft.wave_files = vec![wav("out.wav", &["V(out)", "V(out)/2"])];
    });
    let mut page = Page::open_on(app, SimulationPage::Analyses);
    let says = |page: &Page, words: &str| page.texts.iter().any(|text| text.contains(words));
    assert!(!says(&page, "steady"), "{:?}", page.texts);
    assert!(
        says(&page, ".wave out.wav 16 44.1k V(out) {V(out)/2}"),
        "{:?}",
        page.texts
    );

    page.click("Stop at steady state");
    assert!(says(&page, " steady nodiscard"), "{:?}", page.texts);
    page.click("Keep start-up");
    page.retype("Tolerance", "2m");
    page.retype("Cycles", "4");
    page.retype("Switching node", "out");
    assert!(
        says(
            &page,
            "5u steady\n.options sstol=2m ststclocks=4 ststnode=out"
        ),
        "{:?}",
        page.texts
    );

    let steady = page
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan")
        .instances()
        .iter()
        .find_map(|instance| match instance.draft() {
            rspice_app_state::simulation::plan::AnalysisDraft::Transient(tran) => {
                Some(tran.steady.clone())
            }
            _ => None,
        })
        .expect("the transient");
    assert!(steady.enabled && !steady.keep_startup, "{steady:?}");
    assert_eq!(
        (
            steady.tolerance.as_str(),
            steady.delay.as_str(),
            steady.cycles.as_str(),
            steady.node.as_str()
        ),
        ("2m", "", "4", "out")
    );
}

/// A WAV row whose signal names a net the design does not have, or whose
/// file leaves the design's folder, is refused before Run, in words: the
/// first as the design's names say it, the second in plain ones that say
/// what to type instead, without the card's keyword as their subject.
#[test]
fn a_wav_row_the_run_cannot_write_is_refused_before_run() {
    let refusals = |rows: Vec<TranWaveFile>| {
        let dir = design_folder("wave-refused");
        let mut app = driven_rc();
        app.state.model.schematic.session.current_file = Some(dir.join("rc.rsch"));
        edit_the_transient(&mut app.state, |draft| draft.wave_files = rows);
        app.invalidate_simulation_preflight();
        start(&mut app.state, &mut app.simulation_controller, false);
        app.settle_preflight();
        let _ = std::fs::remove_dir_all(dir);
        preflight_blockers(&app)
            .iter()
            .map(|issue| issue.observed.clone())
            .collect::<Vec<_>>()
    };
    let unknown = refusals(vec![wav("out.wav", &["V(nope)"])]);
    assert!(
        unknown.iter().any(|reason| reason.contains("No net nope")),
        "{unknown:?}"
    );
    let outside = refusals(vec![wav("../out.wav", &["V(out)"])]);
    assert!(
        outside.iter().any(|reason| reason.contains(
            "The WAV file ../out.wav is outside the design's folder, and a run writes files \
             only inside that folder. Name it relative to the folder instead, such as out.wav."
        )),
        "{outside:?}"
    );
}

/// A transient that stops at steady state writes its WAV file beside the
/// design, and its run's log says, as the CLI does, when steady state came,
/// once, the window kept, the state that settled last, its residual as a
/// percent, and the efficiency, then names the file it saved. A run whose
/// stop time comes first warns once that it never found steady state, with
/// the stop time.
#[test]
fn a_steady_run_writes_its_wav_file_and_logs_what_it_found() {
    use rspice_vocabulary::diagnostics::LogSeverity;
    // The engine's lines reach a run's log through the process logger.
    rspice_app_state::diagnostics::engine_log::studio_logger_for_tests();
    let dir = design_folder("wave-run");
    let mut app = driven_rc();
    app.state.model.schematic.session.current_file = Some(dir.join("rc.rsch"));
    edit_the_transient(&mut app.state, |draft| {
        draft.steady.enabled = true;
        draft.steady.keep_startup = false;
        draft.steady.cycles = "2".to_owned();
        draft.wave_files = vec![wav("out.wav", &["V(out)"])];
    });
    let _ = ran(&mut app, "out");
    let bytes = std::fs::read(dir.join("out.wav")).expect("the run wrote its WAV file");
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let lines = logged(&app);
    let says = |start: &str| {
        lines
            .iter()
            .any(|(severity, line)| *severity == LogSeverity::Info && line.starts_with(start))
    };
    for start in [
        "Steady state reached at ",
        "Steady-state window: ",
        "Efficiency is ",
    ] {
        assert!(says(start), "no line starts {start:?}: {lines:#?}");
    }
    assert!(
        !lines
            .iter()
            .any(|(_, line)| line.starts_with("steady state found")),
        "the engine states steady state again: {lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|(_, line)| line.contains(" settled last: ") && line.ends_with(" % of its swing")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|(_, line)| {
            line.starts_with("Saved the WAV file to ")
                && line.ends_with("out.wav")
                && !line.contains(r"\\?\")
        }),
        "{lines:#?}"
    );

    edit_the_transient(&mut app.state, |draft| {
        draft.stop = "1500u".to_owned();
        draft.wave_files.clear();
    });
    app.state.model.simulation.retained.runs.clear();
    let _ = ran(&mut app, "out");
    let lines = logged(&app);
    let not_reached = lines
        .iter()
        .filter(|(_, line)| line.contains("not reached"))
        .collect::<Vec<_>>();
    assert!(
        matches!(
            not_reached.as_slice(),
            [(LogSeverity::Warning, line)]
                if line.starts_with("Steady state not reached by the stop time, 1.5 ms, after ")
                    && line.ends_with("; the run keeps every point")
        ),
        "{lines:#?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
