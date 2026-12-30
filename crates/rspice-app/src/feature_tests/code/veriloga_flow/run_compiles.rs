//! What a run compiles is the module's as much as what Compile compiles: a
//! module a run compiled reads as compiled and is listed on the Console's
//! Compile channel, and the run's values go stale once the module is
//! edited.

use super::*;
use crate::workbench::app::veriloga_interface_tests::edit_source;
use rspice_app_code::workbench::documents::source_editing::{self, VerilogAModuleStanding};
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::workbench::app_state::diagnostic_store::{DiagnosticLevel, listing::listing};
use rspice_app_workbench::workbench::state::ConsoleChannel;

/// Bring `view` to the front in Design.
fn open(user: &mut User, view: &CellViewRef) {
    user.app.state.open_workspace_view(view.clone());
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
}

/// Where the module in front stands.
fn standing(user: &User) -> VerilogAModuleStanding {
    let selected = source_editing::selected_veriloga_source_in(&user.app.state.model)
        .expect("a Verilog-A view is open");
    source_editing::veriloga_standing(&user.app.state.code.source_editing.veriloga, &selected)
}

/// The Compile channel's lines.
fn compile_channel(user: &User) -> Vec<String> {
    let log = user.app.state.model.veriloga_compile_log.log();
    (0..log.lines().len())
        .map(|line| log.lines()[line].message.clone())
        .collect()
}

/// The module edited and run without a Compile: the run compiles the text
/// as it stands, solves it, and the module then reads as compiled, by the
/// run; its next edit leaves the run's values stale; and what the module
/// printed opens the Console on the run's own log.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_module_a_run_compiled_reads_compiled_and_its_values_go_stale_once_it_changes() {
    let (mut user, device) = wired_device();
    let top = user
        .app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    open(&mut user, &device.view);
    let doubled = MODULE.replace(
        "  analog V(out, gnd) <+ gain * (V(inp) - V(inn));\n",
        "  analog begin\n    $strobe(\"gain=%g\", gain);\n    V(out, gnd) <+ 2 * gain * (V(inp) - V(inn));\n  end\n",
    );
    assert_ne!(doubled, MODULE);
    edit_source(&mut user.app, &doubled);
    user.settle();
    assert_eq!(standing(&user), VerilogAModuleStanding::Edited);

    open(&mut user, &top);
    let outcome = run_plan(&mut user, &device);
    assert!(
        outcome
            .out_volts
            .iter()
            .all(|volts| ((volts - 10.0) / 10.0).abs() <= 1e-9),
        "the run solved the edited text: {:?}",
        outcome.out_volts
    );
    assert!(user.app.state.model.shown_values_out_of_date().is_none());
    let run = user
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .map(|run| run.id)
        .max()
        .expect("the run is retained");
    assert_eq!(
        user.app.state.workbench.console_view.channel,
        ConsoleChannel::Run(run),
        "the Console reads the log the module printed to"
    );
    assert!(
        compile_channel(&user)
            .iter()
            .any(|line| line.starts_with("Compiled vcvs_gain for a run")),
        "{:#?}",
        compile_channel(&user)
    );

    open(&mut user, &device.view);
    assert!(
        matches!(standing(&user), VerilogAModuleStanding::Compiled { .. }),
        "{:?}",
        standing(&user)
    );
    edit_source(&mut user.app, MODULE);
    user.settle();
    assert!(
        user.app.state.model.shown_values_out_of_date().is_some(),
        "the run's values are of the module before this edit"
    );
}

/// The default the cell of `view` states for the module's `gain`.
fn stated_gain(user: &User, view: &CellViewRef) -> Option<String> {
    let cell = user
        .app
        .state
        .model
        .library_manager
        .get_library(&view.library)
        .and_then(|library| library.get_cell(&view.cell))
        .expect("the module's cell");
    rspice_design::library::metadata::cell_parameter_contract(cell, cell.get_view(&view.view))
        .expect("the module's parameters")
        .into_iter()
        .find(|parameter| parameter.name == "gain")
        .and_then(|parameter| parameter.default_value)
}

/// Press Run and frame until the run is done and nothing more is moving.
#[cfg(not(target_arch = "wasm32"))]
fn run_to_the_end(user: &mut User) {
    let before = user.app.state.model.simulation.retained.runs.len();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.frame(Vec::new());
    user.wait_for("the run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before && !simulation.execution.has_active_execution()
    });
    user.settle();
}

/// A default edited in the source and run without a Compile is the one the
/// module's instances state from then on, and the run stays current. While a
/// dialog is open over the design the cell keeps what it stated, and the
/// module reads as edited; it is taken in once the dialog closes.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_default_a_run_compiled_is_the_cells_once_no_dialog_is_open() {
    let (mut user, device) = wired_device();
    let top = user
        .app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    open(&mut user, &device.view);
    let stated = stated_gain(&user, &device.view);
    edit_source(&mut user.app, &MODULE.replace("gain = 10", "gain = 20"));
    user.settle();
    open(&mut user, &top);

    let before = user.app.state.model.simulation.retained.runs.len();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.app.state.shell.about = true;
    user.wait_for("the run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before && !simulation.execution.has_active_execution()
    });
    assert_eq!(stated_gain(&user, &device.view), stated);

    user.app.state.shell.about = false;
    user.settle();
    let taken = stated_gain(&user, &device.view).expect("the new default");
    assert_eq!(taken.parse::<f64>().ok(), Some(20.0), "{taken}");
    let model = &user.app.state.model;
    let run = model.simulation.active_run().expect("the run is shown");
    assert!(!model.veriloga_changed_since(run));
    open(&mut user, &device.view);
    assert!(
        matches!(standing(&user), VerilogAModuleStanding::Compiled { .. }),
        "{:?}",
        standing(&user)
    );
}

/// A module whose ports an edit turned is run as it stands, and keeps
/// reading as edited: its cell has not taken the ports in.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_module_whose_ports_a_run_met_changed_keeps_reading_edited() {
    let (mut user, device) = wired_device();
    let top = user
        .app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    open(&mut user, &device.view);
    let turned = MODULE.replace("  input inp, inn;\n", "  inout inp, inn;\n");
    assert_ne!(turned, MODULE);
    edit_source(&mut user.app, &turned);
    user.settle();
    open(&mut user, &top);
    run_to_the_end(&mut user);

    open(&mut user, &device.view);
    assert_eq!(standing(&user), VerilogAModuleStanding::Edited);
}

/// Press Run and frame until its check has refused the design. Returns what
/// Problems lists as errors, each with its subject and the place it names.
#[cfg(not(target_arch = "wasm32"))]
fn errors_of_a_refused_run(user: &mut User) -> Vec<[String; 3]> {
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.frame(Vec::new());
    user.wait_for("the run's refusal", |app| {
        let preflight = &app.state.runs.preflight;
        preflight.checking.is_none()
            && preflight
                .report
                .as_ref()
                .is_some_and(|report| !report.blockers.is_empty())
    });
    user.settle();
    let listed = listing(&user.app.state);
    (0..listed.len())
        .filter_map(|row| listed.row(row))
        .filter(|row| row.level == DiagnosticLevel::Error)
        .map(|row| [row.message.to_owned(), row.subject, row.location])
        .collect()
}

/// A run of a design whose module does not compile lists the module's own
/// errors, each at its file and line, and nothing that only says the module
/// failed.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_refused_for_a_module_lists_the_modules_own_errors() {
    let (mut user, device) = wired_device();
    let top = user
        .app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    open(&mut user, &device.view);
    edit_source(
        &mut user.app,
        &MODULE.replace("+ gain * (V(inp)", "+ gian * (V(inp)"),
    );
    user.settle();
    open(&mut user, &top);

    let errors = errors_of_a_refused_run(&mut user);
    let [[message, file, location]] = errors.as_slice() else {
        panic!("one mistake is one row: {errors:#?}");
    };
    assert!(message.contains("gian"), "{message}");
    assert_eq!(file, "vcvs_gain.va");
    assert_eq!(location, "line 9 \u{b7} column 25");

    open(&mut user, &device.view);
    assert!(
        matches!(standing(&user), VerilogAModuleStanding::Failed { .. }),
        "{:?}",
        standing(&user)
    );
}

/// An instance's value that names nothing defined is refused by the name of
/// the instance and of its parameter.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_refused_for_an_undefined_value_names_the_instance_and_the_parameter() {
    let (mut user, _) = wired_device();
    let placed = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.library_cell.is_some())
        .expect("the placed device")
        .clone();
    let mut undefined = placed.clone();
    undefined.params = undefined.params.replace("gain=5", "gain=abc");
    assert_ne!(undefined.params, placed.params);
    assert_eq!(
        user.app
            .state
            .model
            .edit_component_transaction(&placed, undefined, "edit value"),
        Ok(true)
    );
    user.settle();

    let errors = errors_of_a_refused_run(&mut user);
    assert_eq!(
        errors
            .iter()
            .map(|[message, ..]| message.as_str())
            .collect::<Vec<_>>(),
        [format!(
            "'{}' sets gain to 'abc', but nothing defines 'abc'.",
            placed.name
        )],
    );
}

/// Each compile is listed on the Compile channel with its module, its time
/// and how it ended, and a failed one with each error at its file and line.
#[test]
fn the_compile_channel_lists_each_compile_and_each_error_at_its_line() {
    let (mut user, _, _) = new_device("cond", ["", "", "p n"]);
    let broken = "`include \"disciplines.vams\"\nmodule cond(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ gg * V(p, n);\nendmodule\n";
    edit_source(&mut user.app, broken);
    user.settle();
    compile(&mut user);
    edit_source(&mut user.app, &broken.replace("gg", "1m"));
    user.settle();
    compile(&mut user);

    let lines = compile_channel(&user);
    let failed = lines
        .iter()
        .position(|line| line.starts_with("Compile of cond failed in "))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    assert!(lines[failed].ends_with(": 1 error"), "{}", lines[failed]);
    assert!(
        lines[failed + 1].ends_with("(cond.va:5)"),
        "the error names its file and line: {lines:#?}"
    );
    assert!(
        lines[failed + 1..]
            .iter()
            .any(|line| line.starts_with("Compiled cond in ")),
        "{lines:#?}"
    );
    let log = user.app.state.model.veriloga_compile_log.log();
    assert!(
        user.app
            .state
            .model
            .veriloga_compile_log
            .route(failed + 1)
            .is_some(),
        "the error line opens its source"
    );
    assert!(
        log.source(failed).is_none(),
        "a compile's own line names no place"
    );
}
