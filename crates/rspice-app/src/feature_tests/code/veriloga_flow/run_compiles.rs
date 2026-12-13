//! What a run compiles is the module's as much as what Compile compiles: a
//! module a run compiled reads as compiled and is listed on the Console's
//! Compile channel, and the run's values go stale once the module is
//! edited.

use super::*;
use crate::workbench::app::veriloga_interface_tests::edit_source;
use rspice_app_code::workbench::documents::source_editing::{self, VerilogAModuleStanding};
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
    assert!(!user.app.state.model.veriloga_changed_since_shown_run());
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
        user.app.state.model.veriloga_changed_since_shown_run(),
        "the run's values are of the module before this edit"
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
