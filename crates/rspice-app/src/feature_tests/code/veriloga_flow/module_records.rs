//! Each Verilog-A module keeps where it stands with the compiler, whatever
//! else the reader opens or compiles: a result lands on its own module, a
//! second Compile waits its turn, a reopened project reads as it was left,
//! and the check made while the text is written stands in Problems for a
//! compile of older text.

use super::*;
use crate::workbench::app::veriloga_interface_tests::edit_source;
use rspice_app_code::workbench::documents::source_editing::{self, VerilogAModuleStanding};
use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

/// A two-terminal conductance that reads a variable before it assigns it,
/// which the compiler states in one warning.
fn conductance(module: &str) -> String {
    format!(
        "`include \"disciplines.vams\"\nmodule {module}(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = 1m;\n  real held;\n  analog begin\n    I(p, n) <+ held * V(p, n);\n    held = g;\n  end\nendmodule\n"
    )
}

/// The code of the warning [`conductance`] draws.
const HELD: &str = "VA-SEM-RETAINED-VARIABLE";

/// A second device in the project of `user`, made from the top schematic's
/// canvas as the first was. Returns its view, which Design shows.
fn second_device(user: &mut User, top: &CellViewRef, cell: &str) -> CellViewRef {
    user.app.state.open_workspace_view(top.clone());
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    let canvas = user.expect("Schematic canvas");
    user.press(canvas.center(), egui::PointerButton::Secondary);
    user.settle();
    user.click("New Verilog-A device…");
    let form = &mut user.app.state.code.new_veriloga_device;
    form.name = cell.to_owned();
    form.ports = crate::workbench::app::veriloga_flow_tests::port_rows(["", "", "p n"]);
    user.settle();
    user.click("Create");
    let view = CellViewRef::new(&top.library, cell, "veriloga");
    assert_eq!(user.app.state.model.workspace.content.active_view, view);
    view
}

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

/// The codes of the Verilog-A findings Problems lists.
fn listed_codes(user: &User) -> Vec<String> {
    let listed = listing(&user.app.state);
    (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.code.to_owned())
        .filter(|code| code.starts_with("VA-"))
        .collect()
}

/// A cell of the project's own library whose Verilog-A view holds
/// `source`, put in the project as an import puts one, with no compile.
fn uncompiled_cell(user: &mut User, library: &str, cell: &str, source: &str) -> CellViewRef {
    use rspice_app_state::state::{Cell, ProjectSourceBundle, ProjectSourceOwner, View, ViewType};

    let reference = CellViewRef::new(library, cell, "veriloga");
    let mut view = View::new("veriloga", ViewType::VerilogA);
    view.metadata
        .insert("veriloga.module".to_owned(), cell.to_owned());
    view.metadata
        .insert("veriloga.ports".to_owned(), r#"["p","n"]"#.to_owned());
    let mut library_cell = Cell::new(cell);
    library_cell.add_view(view);
    let model = &mut user.app.state.model;
    model
        .library_manager
        .get_library_mut(library)
        .expect("the project's library")
        .add_cell(library_cell);
    model.workspace.content.project_metadata_dirty = true;
    let bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(reference.clone()),
        format!("{cell}.va"),
        source,
        [],
        [],
    )
    .expect("a valid cell-view bundle");
    model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .expect("one bundle per cell view");
    model.workspace.content.project_sources_dirty = true;
    reference
}

fn wait_for_the_compiles(user: &mut User) {
    user.wait_for("the compiles", |app| {
        !app.state.code.source_editing.veriloga.compiles.busy()
    });
    user.settle();
}

/// Compile A, then B, then go back to A: A still reads as compiled, with
/// its parameters and its warning, and Problems lists both modules'.
#[test]
fn a_module_compiled_before_another_still_reads_compiled_with_its_findings() {
    let (mut user, top, a) = new_device("cond_a", ["", "", "p n"]);
    edit_source(&mut user.app, &conductance("cond_a"));
    user.settle();
    compile(&mut user);
    let b = second_device(&mut user, &top, "cond_b");
    edit_source(&mut user.app, &conductance("cond_b"));
    user.settle();
    compile(&mut user);

    open(&mut user, &a);
    assert_eq!(
        standing(&user),
        VerilogAModuleStanding::Compiled {
            warnings: 1,
            notes: 0,
            ports_differ: false
        }
    );
    let selected = source_editing::selected_veriloga_source_in(&user.app.state.model).unwrap();
    let receipt =
        source_editing::veriloga_receipt(&user.app.state.code.source_editing.veriloga, &selected)
            .expect("A's compile is A's");
    assert_eq!(
        receipt.compilation.report().abi.module_name.as_str(),
        "cond_a"
    );
    assert_eq!(receipt.compilation.report().abi.parameters.len(), 1);
    let warnings = listed_codes(&user)
        .into_iter()
        .filter(|code| code == HELD)
        .count();
    assert_eq!(warnings, 2, "each module's warning is listed");
    open(&mut user, &b);
    assert!(matches!(
        standing(&user),
        VerilogAModuleStanding::Compiled { warnings: 1, .. }
    ));
}

/// A compile started on a module lands on it after the schematic has come
/// to the front.
#[test]
fn a_compile_lands_on_its_module_after_the_schematic_comes_to_the_front() {
    let (mut user, top, device) = new_device("cond", ["", "", "p n"]);
    edit_source(&mut user.app, &conductance("cond"));
    user.settle();
    assert_eq!(standing(&user), VerilogAModuleStanding::Edited);
    user.app
        .execute_command_key(SourceCommand::CompileVerilogA.key());
    user.settle();
    open(&mut user, &top);
    wait_for_the_compiles(&mut user);

    open(&mut user, &device);
    assert!(matches!(
        standing(&user),
        VerilogAModuleStanding::Compiled { .. }
    ));
}

/// Compile pressed on B while A compiles is not refused: B waits, and both
/// land, each on its own module.
#[test]
fn a_compile_asked_for_while_another_runs_waits_and_both_land() {
    let (mut user, top, a) = new_device("cond_a", ["", "", "p n"]);
    edit_source(&mut user.app, &conductance("cond_a"));
    user.settle();
    let b = second_device(&mut user, &top, "cond_b");
    edit_source(&mut user.app, &conductance("cond_b"));
    user.settle();

    open(&mut user, &a);
    user.app
        .execute_command_key(SourceCommand::CompileVerilogA.key());
    user.settle();
    open(&mut user, &b);
    assert!(
        user.app
            .command_key_enabled(SourceCommand::CompileVerilogA.key()),
        "B can be compiled while A compiles"
    );
    user.app
        .execute_command_key(SourceCommand::CompileVerilogA.key());
    wait_for_the_compiles(&mut user);

    for view in [&a, &b] {
        open(&mut user, view);
        assert!(
            matches!(standing(&user), VerilogAModuleStanding::Compiled { .. }),
            "{} compiled",
            view.display_path()
        );
    }
}

/// A project saved and opened again reads as it was left: the module
/// compiled reads as compiled, with its findings, and a module no compile
/// has looked at reads as never compiled.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_reopened_project_reads_each_module_as_it_was_left() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        DestinationAuthority, SaveScope, save_native,
    };

    let (mut user, top, device) = new_device("cond", ["", "", "p n"]);
    edit_source(&mut user.app, &conductance("cond"));
    user.settle();
    compile(&mut user);
    let never = uncompiled_cell(&mut user, &top.library, "plain", &conductance("plain"));
    user.settle();
    let path = std::env::temp_dir().join(format!(
        "rspice-va-records-{}-{}.rspiceproj",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    save_native(
        &mut user.app.state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("the project saves");
    drop(user);

    let mut reopened = User::new(RSpiceApp::test_instance());
    assert!(
        reopened.app.state.load_project_from_path(&path),
        "the project reopens"
    );
    open(&mut reopened, &device);
    assert_eq!(
        standing(&reopened),
        VerilogAModuleStanding::Compiled {
            warnings: 1,
            notes: 0,
            ports_differ: false
        }
    );
    assert!(
        listed_codes(&reopened).iter().any(|code| code == HELD),
        "the compile's warning is listed again"
    );
    open(&mut reopened, &never);
    assert_eq!(standing(&reopened), VerilogAModuleStanding::NotCompiled);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".rspice.lock");
    let _ = std::fs::remove_file(std::path::PathBuf::from(lock));
}

/// After a failed compile, an edit is checked as it is written: Problems
/// lists what the editor underlines in the text as it stands, not the
/// failed compile's findings, and empties once the text is put right, with
/// no compile.
#[test]
fn problems_follows_the_check_of_the_text_after_a_failed_compile() {
    let (mut user, _, _) = new_device("cond", ["", "", "p n"]);
    let good = conductance("cond");
    edit_source(
        &mut user.app,
        &good.replace(
            "  parameter real g = 1m;\n",
            "  parameter real g = 1m;\n  real broken = ;\n",
        ),
    );
    user.settle();
    compile(&mut user);
    assert!(matches!(
        standing(&user),
        VerilogAModuleStanding::Failed { .. }
    ));
    let failed = listed_codes(&user);
    assert!(!failed.is_empty());

    let checking = |app: &RSpiceApp| {
        app.state
            .code
            .source_editing
            .veriloga
            .live_check
            .running
            .is_some()
    };
    let checked = |user: &mut User, source: &str| {
        edit_source(&mut user.app, source);
        let edited = user.ctx.input(|input| input.time);
        while !checking(&user.app) {
            user.frame(Vec::new());
            assert!(
                user.ctx.input(|input| input.time) - edited < 2.0,
                "no check started"
            );
        }
        user.wait_for("the check", |app| !checking(app));
        user.settle();
        listed_codes(user)
    };

    let misspelt = good.replace("held = g;", "held = gg;");
    let listed = checked(&mut user, &misspelt);
    assert!(!listed.is_empty(), "the misspelling is listed");
    assert_ne!(listed, failed, "the failed compile's findings are gone");
    let selected = source_editing::selected_veriloga_source_in(&user.app.state.model).unwrap();
    let underlined = source_editing::veriloga_current_diagnostics(
        &user.app.state.code.source_editing.veriloga,
        &selected,
    )
    .expect("the check found something in the text as it stands");
    let underlined = underlined
        .iter()
        .map(|diagnostic| diagnostic.code().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        listed, underlined,
        "Problems lists what the editor underlines"
    );

    let listed = checked(&mut user, &good);
    assert!(
        listed.iter().all(|code| code == HELD),
        "only the warning a clean check finds is left: {listed:?}"
    );
    assert!(
        user.app
            .state
            .code
            .source_editing
            .veriloga
            .compiles
            .running()
            .is_none(),
        "nothing was compiled"
    );
}
