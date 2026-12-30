//! File ▸ Export ▸ Netlist on the application: the SPICE export run outside
//! the application against the application's own run.

use crate::workbench::app::veriloga_flow_tests::{CELL, MODULE, run_plan, wired_device};
use rspice_app_code::workbench::menu_bar::netlist_actions::action_export_netlist_with_io;
use rspice_app_code::workbench::menu_bar::netlist_export::{
    GeneratedExport, export_generated_netlist,
};
use rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo;

/// A save dialog that answers with `self.0` and writes that reach the disk.
struct SavesTo(std::path::PathBuf);

impl ExportWorkflowIo for SavesTo {
    fn show_save_dialog(
        &self,
        _config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        Ok(Some(self.0.clone()))
    }

    fn write_text_file(&self, path: &std::path::Path, contents: &str) -> Result<(), String> {
        let folder = path.parent().expect("the export has a folder");
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        std::fs::write(path, contents).map_err(|error| error.to_string())
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// The Netlist page's Export, as the deck alone, through `io`.
fn export_from_the_page(
    app: &mut crate::RSpiceApp,
    io: &(impl ExportWorkflowIo + ?Sized),
) -> Option<std::path::PathBuf> {
    let messages = app.state.workbench.messages();
    export_generated_netlist(
        &mut app.state.model,
        &mut app.state.code.export_checks,
        &app.state.code.generated,
        GeneratedExport::Deck,
        io,
        messages,
    )
    .expect("the page exports the netlist")
}

/// File ▸ Export ▸ Netlist in SPICE, saved to `path`.
pub(crate) fn export_spice(app: &mut crate::RSpiceApp, path: &std::path::Path) {
    action_export_netlist_with_io(
        &mut app.state.model,
        &mut app.state.workbench,
        &mut app.state.code.export_checks,
        &SavesTo(path.to_path_buf()),
    );
    if !path.exists() {
        panic!(
            "the export writes the deck: {:?} {:?}",
            app.state
                .workbench
                .prompt
                .as_ref()
                .map(|prompt| &prompt.text),
            app.state
                .model
                .notices
                .take()
                .into_iter()
                .map(|notice| format!("{}: {}", notice.title, notice.detail))
                .collect::<Vec<_>>()
        );
    }
}

/// A SPICE export runs outside the application as the design runs in it.
/// The device's Verilog-A is copied beside the deck and named by its
/// relative path, so the folder moved whole still runs; the deck carries the
/// plan's transient, and on the deck route it drives the device's output
/// through the same samples, to the bit, as the application's Run plan.
#[test]
fn a_spice_export_moved_whole_runs_as_the_application_runs_the_design() {
    let (mut user, device) = wired_device();
    // The deck is held to Run plan point for point over a transient. A first
    // Run of a drawing whose only source is DC would choose an operating
    // point, so the plan is given its transient before that Run.
    let plan = user
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the plan resolves");
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let rspice_simulation_contract::analysis_draft::AnalysisDraft::Transient(setup) = draft {
            "1m".clone_into(&mut setup.stop);
        }
    })
    .expect("the transient takes its stop time");
    let outcome = run_plan(&mut user, &device);
    let folder = std::env::temp_dir().join(format!("rspice_spice_export_{}", std::process::id()));
    let moved = folder.with_extension("moved");
    for stale in [&folder, &moved] {
        let _ = std::fs::remove_dir_all(stale);
    }
    export_spice(&mut user.app, &folder.join("amp.spice"));
    std::fs::rename(&folder, &moved).expect("the export moves whole");
    let path = moved.join("amp.spice");
    let deck = std::fs::read_to_string(&path).expect("the deck is written");

    // The Netlist page's Export and New deck from netlist write that deck
    // too, its Verilog-A beside it; the new deck under its title line.
    super::netlist_generation::built_page(&mut user.app);
    let page = folder.with_extension("page");
    let _ = std::fs::remove_dir_all(&page);
    export_from_the_page(&mut user.app, &SavesTo(page.join("amp.spice")));
    let saved = folder.with_extension("saved");
    let _ = std::fs::remove_dir_all(&saved);
    std::fs::create_dir_all(&saved).expect("a folder for the new deck");
    assert!(
        user.app
            .state
            .save_generated_as_deck_at(&saved.join("amp.spice")),
        "New deck from netlist writes the deck"
    );
    // The new deck ends its last line, which the export leaves as the
    // generator wrote it.
    let deck = deck.trim_end_matches('\n');
    for (route, folder, deck_text) in [
        (
            "Export on the Netlist page",
            &page,
            std::fs::read_to_string(page.join("amp.spice")).expect("the page's deck"),
        ),
        (
            "New deck from netlist",
            &saved,
            std::fs::read_to_string(saved.join("amp.spice"))
                .expect("the new deck")
                .split_once('\n')
                .expect("the new deck's title line")
                .1
                .to_owned(),
        ),
    ] {
        assert_eq!(
            deck_text.trim_end_matches('\n'),
            deck,
            "{route} writes File ▸ Export ▸ Netlist's deck"
        );
        let source = std::path::Path::new("amp_veriloga")
            .join(CELL)
            .join(format!("{CELL}.va"));
        assert_eq!(
            std::fs::read_to_string(folder.join(&source)).expect("the source is beside the deck"),
            MODULE,
            "{route} writes the Verilog-A beside the deck"
        );
        let _ = std::fs::remove_dir_all(folder);
    }

    assert!(!deck.contains("__rspice_"), "{deck}");
    assert!(
        deck.lines()
            .any(|line| line.trim_start().to_ascii_lowercase().starts_with(".tran")),
        "the deck carries the plan's transient:\n{deck}"
    );
    let mut sources = deck
        .lines()
        .filter_map(rspice_core::netlist::parse_veriloga_source_directive);
    let source = sources
        .next()
        .unwrap_or_else(|| panic!("the deck names its source:\n{deck}"));
    assert!(sources.next().is_none(), "one source expected:\n{deck}");

    let model = &user.app.state.model;
    let binding = rspice_design::hierarchy::project_veriloga_binding_for_view(
        model.workspace.content.project.id(),
        &model.workspace.content.project_sources,
        model.library_manager.catalog(),
        &device.view,
    )
    .expect("the device has a project source");
    let alias = source.model_name.as_deref().expect("source alias");
    assert!(
        alias.eq_ignore_ascii_case(binding.netlist_alias()),
        "{deck}"
    );
    assert_eq!(
        source.selected_module.as_deref(),
        Some(binding.selected_module())
    );
    let folder = std::path::Path::new("amp_veriloga").join(CELL);
    assert_eq!(source.file_path, folder.join(format!("{CELL}.va")));
    assert_eq!(source.include_paths, [folder]);
    assert!(source.defines.is_empty() && source.undefines.is_empty());
    assert_eq!(
        std::fs::read_to_string(moved.join(&source.file_path))
            .expect("the source is beside the deck"),
        MODULE
    );
    let out = deck
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|tokens| {
            tokens.len() > 5
                && tokens[0].starts_with(['X', 'x'])
                && tokens[5].eq_ignore_ascii_case(alias)
        })
        .map(|tokens| tokens[3].to_owned())
        .unwrap_or_else(|| panic!("the deck instantiates {alias}:\n{deck}"));

    let run = rspice_app_runs::simulation::controller::test_execution::run_manual_batch_at(
        deck,
        &path,
        rspice_results::run::SimulationRunLifecycle::Completed,
    );
    let _ = std::fs::remove_dir_all(&moved);
    // The deck route names a node's voltage by the node; both it and Run
    // plan on default outputs keep every point the transient accepted. The
    // same solve is the same trace, point for point.
    let name = format!("V({out})");
    let waves = || {
        run.analyses
            .iter()
            .flat_map(|analysis| analysis.waveforms.iter())
    };
    let exported = waves()
        .find(|wave| wave.name.eq_ignore_ascii_case(&out))
        .unwrap_or_else(|| {
            panic!(
                "the exported run keeps {name}: {:?}",
                waves().map(|wave| wave.name.as_str()).collect::<Vec<_>>()
            )
        });
    assert_eq!(
        exported.y.len(),
        outcome.out_volts.len(),
        "{name} on the accepted points"
    );
    for (exported, ran) in exported
        .y
        .read_whole()
        .unwrap()
        .iter()
        .zip(&outcome.out_volts)
    {
        assert_eq!(
            exported.to_bits(),
            ran.to_bits(),
            "{name}: {exported} against {ran}"
        );
    }
}

/// The analysis cards of `deck`, as written.
fn analysis_cards(deck: &str) -> Vec<String> {
    deck.lines()
        .filter(|line| {
            line.split_whitespace().next().is_some_and(|card| {
                [".tran", ".op", ".ac", ".dc", ".noise", ".tf"]
                    .iter()
                    .any(|analysis| card.eq_ignore_ascii_case(analysis))
            })
        })
        .map(str::to_owned)
        .collect()
}

/// Exported before the first Run, the deck runs the analysis that Run
/// chooses from the drawing's sources, not the placeholder transient a plan
/// nobody has edited holds: five periods of a 1 kHz sine, and an operating
/// point where nothing changes with time. The cards are the run's own.
#[test]
fn an_export_before_the_first_run_runs_the_analysis_run_chooses() {
    use crate::workbench::app::veriloga_flow_tests::User;
    use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
    use std::time::{Duration, Instant};

    for (example, chosen) in [
        ("Opamp Inverting Amplifier", ".tran 0.000005 0.005"),
        ("Voltage Divider", ".op"),
    ] {
        let mut app = crate::RSpiceApp::test_instance();
        app.state.open_project_session();
        rspice_app_state::workbench::examples::load_example(
            example,
            &mut app.state.model.schematic,
        );
        app.state.sync_active_schematic_to_workspace();
        let mut user = User::new(app);
        let folder =
            std::env::temp_dir().join(format!("rspice_first_export_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = folder.join("design.spice");
        export_spice(&mut user.app, &path);
        let exported = std::fs::read_to_string(&path).expect("the deck is written");
        let _ = std::fs::remove_dir_all(&folder);

        let runs_before = user.app.state.model.simulation.retained.runs.len();
        user.app.execute_command_key(SimulateCommand::Run.key());
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut ran = None;
        loop {
            if let Some((deck, _)) = user.app.simulation_controller.retained_run_deck() {
                ran = Some(deck.to_owned());
            }
            let state = &user.app.state;
            if state.model.simulation.retained.runs.len() > runs_before
                && !state.model.simulation.execution.has_active_execution()
            {
                break;
            }
            assert!(Instant::now() < deadline, "{example}: the run finishes");
            std::thread::sleep(Duration::from_millis(5));
            user.frame(Vec::new());
        }
        let ran = ran.unwrap_or_else(|| panic!("{example}: Run prepares a deck"));
        assert_eq!(
            analysis_cards(&ran),
            [chosen],
            "{example}: Run chooses from the sources:\n{ran}"
        );
        assert_eq!(
            analysis_cards(&exported),
            analysis_cards(&ran),
            "{example}: the exported deck runs what Run runs:\n{exported}"
        );
    }
}

/// A save dialog that keeps the name it was asked to suggest, and answers
/// with `self.path`.
struct SuggestsName {
    path: std::path::PathBuf,
    suggested: std::cell::RefCell<Option<String>>,
}

impl ExportWorkflowIo for SuggestsName {
    fn show_save_dialog(
        &self,
        config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        self.suggested.replace(Some(config.default_name.to_owned()));
        Ok(Some(self.path.clone()))
    }

    fn write_text_file(&self, path: &std::path::Path, contents: &str) -> Result<(), String> {
        SavesTo(path.to_path_buf()).write_text_file(path, contents)
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Exported from inside a block, the netlist is still the design the test
/// runs, and the save dialog suggests that design's name, not the block's.
#[test]
fn a_netlist_exported_from_inside_a_block_is_named_after_its_design() {
    use rspice_app_design::workbench::app::dialogs::hierarchy::create::{
        commit_create_hierarchy, open_create_hierarchy_dialog,
    };
    let mut app = crate::RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    let top = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let block = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| component.name == "R1" || component.name == "C1")
        .map(|component| component.id)
        .collect::<Vec<_>>();
    for id in block {
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    open_create_hierarchy_dialog(&mut app.state.design.create_hierarchy, &mut app.state.model);
    app.state.design.create_hierarchy.descend = true;
    commit_create_hierarchy(
        &mut app.state.design.create_hierarchy,
        &mut app.state.design.symbol,
        &mut app.state.model,
        &app.state.workbench,
    )
    .expect("the block is created");
    let inside = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    assert_ne!(inside.cell, top.cell, "the reader stands inside the block");

    let folder = std::env::temp_dir().join(format!("rspice_block_export_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let io = SuggestsName {
        path: folder.join("design.spice"),
        suggested: std::cell::RefCell::new(None),
    };
    action_export_netlist_with_io(
        &mut app.state.model,
        &mut app.state.workbench,
        &mut app.state.code.export_checks,
        &io,
    );
    let deck = std::fs::read_to_string(folder.join("design.spice")).expect("the deck is written");
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        deck.lines()
            .any(|line| line.to_ascii_lowercase().starts_with(".subckt")),
        "the deck holds the block as a cell of the design:\n{deck}"
    );
    assert_eq!(io.suggested.take(), Some(format!("{}.spice", top.cell)));

    // The Netlist page's Export suggests the design's name too.
    super::netlist_generation::built_page(&mut app);
    let _ = std::fs::remove_dir_all(&folder);
    let written = export_from_the_page(&mut app, &io);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(written, Some(folder.join("design.spice")));
    assert_eq!(io.suggested.take(), Some(format!("{}.spice", top.cell)));
}

/// What Run refuses in the design `user` holds: Run pressed, and the check
/// it makes before solving waited out.
pub(super) fn run_refusals(
    user: &mut crate::workbench::app::veriloga_flow_tests::User,
) -> Vec<rspice_app_state::state::PreflightIssue> {
    use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
    use std::time::{Duration, Instant};
    user.app.execute_command_key(SimulateCommand::Run.key());
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        user.frame(Vec::new());
        let preflight = &user.app.state.runs.preflight;
        if preflight.checking.is_none()
            && let Some(report) = &preflight.report
            && !report.blockers.is_empty()
        {
            return report.blockers.clone();
        }
        assert!(Instant::now() < deadline, "Run refuses the design");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The Console lines recorded from `from` on, with their severity.
fn console_from(
    app: &crate::RSpiceApp,
    from: usize,
) -> Vec<(rspice_app_state::diagnostics::LogSeverity, String)> {
    app.state
        .model
        .log_buffer
        .entries()
        .skip(from)
        .map(|entry| (entry.severity, entry.message.clone()))
        .collect()
}

/// The Console lines of severity `severity` recorded from `from` on, once
/// the checks of the exports made since have ended, frames drawn meanwhile.
fn console_after_checks(
    user: &mut crate::workbench::app::veriloga_flow_tests::User,
    from: usize,
    severity: rspice_app_state::diagnostics::LogSeverity,
) -> Vec<String> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(300);
    while !user.app.state.code.export_checks.is_empty() {
        assert!(Instant::now() < deadline, "the export's check ends");
        std::thread::sleep(Duration::from_millis(5));
        user.frame(Vec::new());
    }
    console_from(&user.app, from)
        .into_iter()
        .filter(|(said, _)| *said == severity)
        .map(|(_, line)| line)
        .collect()
}

/// A design Run refuses is exported as a netlister exports one: the deck is
/// written, models left to the simulator, and the Console says in Run's own
/// words what Run refuses in it, from a check that flattens the deck once,
/// away from the frame. A transient whose stop time does not read has no
/// card to write, so that export is refused, in the sentence Run gives.
#[test]
fn an_export_of_a_design_run_refuses_says_what_run_refuses() {
    use crate::workbench::app::veriloga_flow_tests::User;
    use rspice_app_state::diagnostics::LogSeverity;
    let folder = std::env::temp_dir().join(format!("rspice_refused_export_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);

    // A transistor naming a model nothing defines.
    let mut app = crate::RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut app.state.model.schematic,
    );
    let transistor = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name.starts_with('M'))
        .expect("the inverter has a transistor");
    "nosuchmodel".clone_into(&mut transistor.value);
    app.state.sync_active_schematic_to_workspace();
    let mut user = User::new(app);
    let from = user.app.state.model.log_buffer.entries().count();
    let path = folder.join("inverter.spice");
    let checks = rspice_simulation::execution::preparation::model_checks_on_this_thread();
    export_spice(&mut user.app, &path);
    let deck = std::fs::read_to_string(&path).expect("the deck is written");
    assert!(
        deck.to_ascii_lowercase().contains("nosuchmodel"),
        "the deck names the model as drawn:\n{deck}"
    );
    let warnings = console_after_checks(&mut user, from, LogSeverity::Warning);
    assert_eq!(
        rspice_simulation::execution::preparation::model_checks_on_this_thread(),
        checks,
        "neither the export nor a frame flattens the deck to check it"
    );
    let refusal = run_refusals(&mut user)
        .into_iter()
        .find(|blocker| blocker.observed.contains("unknown model"))
        .expect("Run refuses the model");
    assert_eq!(
        warnings,
        [format!(
            "Exported netlist will not run: {}",
            refusal.observed
        )],
        "the export says what Run refuses, in Run's words"
    );
    assert_eq!(
        super::notices_said(&mut user.app),
        [(
            "Exported netlist will not run".to_owned(),
            refusal.observed.clone()
        )],
        "one warning notice says it"
    );

    // A transient whose stop time is not a time.
    let mut app = crate::RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "Opamp Inverting Amplifier",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .unwrap();
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let rspice_simulation_contract::analysis_draft::AnalysisDraft::Transient(setup) = draft {
            "abc".clone_into(&mut setup.stop);
        }
    })
    .unwrap();
    let mut user = User::new(app);
    let from = user.app.state.model.log_buffer.entries().count();
    let path = folder.join("opamp.spice");
    action_export_netlist_with_io(
        &mut user.app.state.model,
        &mut user.app.state.workbench,
        &mut user.app.state.code.export_checks,
        &SavesTo(path.clone()),
    );
    assert!(
        !path.exists(),
        "a deck with no transient card is not written"
    );
    let errors = console_after_checks(&mut user, from, LogSeverity::Error);
    let refusal = run_refusals(&mut user)
        .into_iter()
        .find(|blocker| blocker.check == "Analyses")
        .expect("Run refuses the stop time");
    let headline = refusal.headline.expect("Run heads the refusal");
    let required = refusal.required.expect("Run says what to change");
    let mut required = required.chars();
    let required = required
        .next()
        .map(|first| first.to_lowercase().chain(required).collect::<String>())
        .unwrap_or_default();
    assert_eq!(
        errors,
        [format!("Netlist export failed: {headline}; {required}.")],
        "the export is refused in Run's sentence"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// A save picker that answers with `.0`, and writes what it is given there.
#[cfg(not(target_arch = "wasm32"))]
struct WritesTo(std::path::PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo for WritesTo {
    fn show_save_dialog(
        &self,
        _config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        Ok(Some(self.0.clone()))
    }

    fn write_text_file(&self, path: &std::path::Path, contents: &str) -> Result<(), String> {
        std::fs::write(path, contents).map_err(|error| error.to_string())
    }

    fn write_bytes_file_observed(
        &self,
        destination: &rspice_app_services::workbench::workflows::export_workflow::ObservedExportDestination,
        contents: &[u8],
        _mime_type: &str,
    ) -> Result<(), String> {
        std::fs::write(destination.path(), contents).map_err(|error| error.to_string())
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// The members of the stored .zip `zip`, by name.
#[cfg(not(target_arch = "wasm32"))]
fn stored_members(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
    let u16_at = |at: usize| usize::from(u16::from_le_bytes([zip[at], zip[at + 1]]));
    let u32_at = |at: usize| {
        usize::try_from(u32::from_le_bytes(
            zip[at..at + 4].try_into().expect("four bytes"),
        ))
        .expect("a size")
    };
    let mut members = Vec::new();
    let mut at = 0;
    while u32_at(at) == 0x0403_4b50 {
        let (size, name_len, extra_len) = (u32_at(at + 18), u16_at(at + 26), u16_at(at + 28));
        let name = std::str::from_utf8(&zip[at + 30..at + 30 + name_len]).expect("a UTF-8 name");
        let start = at + 30 + name_len + extra_len;
        members.push((name.to_owned(), zip[start..start + size].to_vec()));
        at = start + size;
    }
    members
}

/// The members of the .zip at `zip`, unpacked into `folder`.
#[cfg(not(target_arch = "wasm32"))]
fn unpack(zip: &std::path::Path, folder: &std::path::Path) {
    let zip = std::fs::read(zip).expect("the .zip");
    for (name, bytes) in stored_members(&zip) {
        let path = folder.join(&name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
        std::fs::write(path, bytes).expect("the member is unpacked");
    }
}

/// Every trace of a run of the deck `text`, a file at `path`.
#[cfg(not(target_arch = "wasm32"))]
fn deck_waves(text: &str, path: &std::path::Path) -> Vec<(String, Vec<f64>)> {
    let run = rspice_app_runs::simulation::controller::test_execution::run_manual_batch_at(
        text,
        path,
        rspice_results::run::SimulationRunLifecycle::Completed,
    );
    run.analyses
        .iter()
        .flat_map(|analysis| analysis.waveforms.iter())
        .map(|wave| {
            (
                wave.name.clone(),
                wave.y.read_whole().expect("the trace").to_vec(),
            )
        })
        .collect()
}

/// The tables a deck's sources read travel in its .zip, whichever of its
/// files names them: one in the deck's folder at its path there, one from
/// elsewhere beside the deck, named there by the include that names it. The
/// .zip unpacked anywhere runs what the deck runs, with the first files gone.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_deck_files_data_files_travel_in_its_zip() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;
    let folder = super::netlist_workflow::Folder::new();
    let elsewhere = super::netlist_workflow::Folder::new();
    let step = elsewhere.write("step.txt", "0 0\n5u 2\n10u 2\n");
    folder.write("data/ramp.txt", "0 0\n10u 1\n");
    let sources = format!(
        "V1 in 0 PWL FILE=\"data/ramp.txt\"\nV2 b 0 PWL FILE=\"{}\"\n",
        step.display().to_string().replace('\\', "/")
    );
    folder.write("lib/sources.inc", &sources);
    let text = "* driven\n.include lib/sources.inc\nR1 in 0 1k\nR2 b 0 1k\n.tran 1u 10u\n.end\n";
    let deck = folder.write("driven.cir", text);
    let original = deck_waves(text, &deck);
    assert!(original.len() > 1, "the deck runs: {original:?}");
    let mut app = super::netlist_workflow::app_with_deck(&deck);
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    frame(&themed_context(), &mut app, DESKTOP);

    let out = super::netlist_workflow::Folder::new();
    std::fs::create_dir_all(&out.0).expect("the folder");
    app.export_workflow_io = Box::new(WritesTo(out.0.join("driven.zip")));
    app.execute_command_key(SourceCommand::ExportDeckFiles.key());
    let unpacked = out.0.join("unpacked");
    unpack(&out.0.join("driven.zip"), &unpacked);

    let read = |name: &str| std::fs::read_to_string(unpacked.join(name)).expect("in the .zip");
    assert_eq!(read("driven.cir"), text);
    assert_eq!(
        read("lib/sources.inc"),
        "V1 in 0 PWL FILE=\"data/ramp.txt\"\nV2 b 0 PWL FILE=\"step.txt\"\n"
    );
    assert_eq!(read("data/ramp.txt"), "0 0\n10u 1\n");
    assert_eq!(read("step.txt"), "0 0\n5u 2\n10u 2\n");
    std::fs::remove_file(&step).expect("the table elsewhere goes");
    assert_eq!(
        deck_waves(text, &unpacked.join("driven.cir")),
        original,
        "the unpacked .zip runs what the deck runs"
    );
}

/// A save picker of a browser, whose saved file finds no other file.
#[cfg(not(target_arch = "wasm32"))]
struct Downloads;

#[cfg(not(target_arch = "wasm32"))]
impl ExportWorkflowIo for Downloads {
    fn show_save_dialog(
        &self,
        _config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        panic!("the export is refused before a file is asked for")
    }

    fn write_text_file(&self, _path: &std::path::Path, _contents: &str) -> Result<(), String> {
        panic!("nothing is written")
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        panic!("nothing is written")
    }

    fn saved_paths_are_reopenable(&self) -> bool {
        false
    }
}

/// The Netlist page's .zip of the generated netlist holds the table a
/// source of the design reads, and names it by its place there. Where a
/// saved file finds no other, File ▸ Export ▸ Netlist refuses the netlist
/// alone and says what to export instead.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_generated_netlists_zip_holds_the_tables_its_sources_read() {
    let folder = super::netlist_workflow::Folder::new();
    let slashed = |path: &std::path::Path| path.display().to_string().replace('\\', "/");
    let step = slashed(&folder.write("step.txt", "0 0\n5u 2\n"));
    let drive = slashed(&folder.write(
        "drive.inc",
        format!("V901 drive 0 PWL FILE=\"{step}\"\nR901 drive 0 1k\n"),
    ));
    let mut app = super::netlist_generation::opamp_app();
    super::netlist_generation::set_note(&mut app, 9_404, &format!(".include \"{drive}\""));
    super::netlist_generation::built_page(&mut app);
    let out = super::netlist_workflow::Folder::new();
    std::fs::create_dir_all(&out.0).expect("the folder");
    let zip = out.0.join("amp.zip");
    let messages = app.state.workbench.messages();
    export_generated_netlist(
        &mut app.state.model,
        &mut app.state.code.export_checks,
        &app.state.code.generated,
        GeneratedExport::Bundle { source_map: false },
        &WritesTo(zip.clone()),
        messages,
    )
    .expect("the page exports the netlist and its files");
    let unpacked = out.0.join("unpacked");
    unpack(&zip, &unpacked);
    let read = |name: &str| std::fs::read_to_string(unpacked.join(name)).expect("in the .zip");
    assert_eq!(read("step.txt"), "0 0\n5u 2\n");
    assert_eq!(
        read("drive.inc"),
        "V901 drive 0 PWL FILE=\"step.txt\"\nR901 drive 0 1k\n"
    );
    assert!(read("amp.spice").contains(".include \"drive.inc\""));

    action_export_netlist_with_io(
        &mut app.state.model,
        &mut app.state.workbench,
        &mut app.state.code.export_checks,
        &Downloads,
    );
    let said = super::notices_said(&mut app);
    assert!(
        said.iter()
            .any(|(_, said)| said.contains("reads other files") && said.contains("in a .zip")),
        "{said:?}"
    );
}

/// Export deck… and Export deck and files (ZIP)… for a deck file: alone,
/// the deck is its file as it was; with its files, the .zip unpacked
/// anywhere runs what the deck runs, an include from the deck's folder at
/// its path there and one from elsewhere beside the deck.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_deck_file_exports_alone_and_with_its_files() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;
    let folder = super::netlist_workflow::Folder::new();
    let elsewhere = super::netlist_workflow::Folder::new();
    let load = elsewhere.write("load.inc", "R2 out 0 1k\n");
    folder.write("models/res.inc", "R1 in out 1k\n");
    let text = format!(
        "* divider\nV1 in 0 1\n.include models/res.inc\n.include \"{}\"\n.tran 1u 10u\n.end\n",
        load.display()
    );
    let deck = folder.write("divider.cir", &text);
    let mut app = super::netlist_workflow::app_with_deck(&deck);
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    for command in [SourceCommand::ExportDeck, SourceCommand::ExportDeckFiles] {
        assert!(
            app.command_key_enabled(command.key()),
            "{command:?} is offered for a deck file"
        );
    }

    let out = super::netlist_workflow::Folder::new();
    std::fs::create_dir_all(&out.0).expect("the folder");
    app.export_workflow_io = Box::new(WritesTo(out.0.join("copy.cir")));
    app.execute_command_key(SourceCommand::ExportDeck.key());
    assert_eq!(
        std::fs::read_to_string(out.0.join("copy.cir")).expect("the deck alone"),
        text
    );

    app.export_workflow_io = Box::new(WritesTo(out.0.join("divider.zip")));
    app.execute_command_key(SourceCommand::ExportDeckFiles.key());
    let unpacked = out.0.join("unpacked");
    unpack(&out.0.join("divider.zip"), &unpacked);
    let zipped_path = unpacked.join("divider.cir");
    let zipped = std::fs::read_to_string(&zipped_path).expect("the deck in the .zip");
    assert!(zipped.contains(".include models/res.inc"), "{zipped}");
    assert!(zipped.contains(".include \"load.inc\""), "{zipped}");
    assert_eq!(
        std::fs::read_to_string(unpacked.join("models").join("res.inc")).expect("res.inc"),
        "R1 in out 1k\n"
    );
    assert_eq!(
        std::fs::read_to_string(unpacked.join("load.inc")).expect("load.inc"),
        "R2 out 0 1k\n"
    );

    let original = deck_waves(&text, &deck);
    assert!(original.len() > 1, "the deck runs: {original:?}");
    assert_eq!(
        deck_waves(&zipped, &zipped_path),
        original,
        "the unpacked .zip runs what the deck runs"
    );
}
