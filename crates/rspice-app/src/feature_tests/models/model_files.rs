//! Add model file…: a vendor op-amp file and a Verilog-A file picked
//! together are read onto one sheet, and Add brings both into the project,
//! the op-amp's subcircuits into the model catalogue and the Verilog-A
//! module as a cell of the library the sheet chose, with no second dialog.

use std::path::{Path, PathBuf};

use egui::{Context, Key, Pos2, Rect, vec2};

use crate::workbench::RSpiceApp;
use rspice_app_models::workbench::models::commands::ModelsCommand;
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_state::workbench::workspace::Workspace;

const OPAMP: &str = "* Vendor op-amp macromodels\n\
.subckt OPA_FAST INP INN VCC VEE OUT\n\
RIN INP INN 10MEG\n\
E1 N1 0 INP INN 100k\n\
R1 N1 OUT 75\n\
.ends OPA_FAST\n\
.subckt OPA_SEALED INP INN VCC VEE OUT\n\
.prot\n\
Zk3Qw8Ur1Ty6Op4As9Df2Gh7Jk5Lz0Xc\n\
.unprot\n\
.ends OPA_SEALED\n\
.model DCLAMP D (IS=1e-14 N=1.05)\n";

const GAIN_STAGE: &str = "`include \"disciplines.vams\"\n\
module gain_stage(inp, out);\n\
inout inp, out; electrical inp, out;\n\
parameter real gain = 10;\n\
analog V(out) <+ gain * V(inp);\n\
endmodule\n";

fn folder(label: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!(
        "rspice-add-model-file-{label}-{}-{}",
        std::process::id(),
        rspice_app_state::time_compat::unix_epoch().as_nanos()
    ));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    folder
}

fn write(folder: &Path, name: &str, text: &str) -> PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, text).expect("the fixture file is written");
    path
}

fn frame(ctx: &Context, app: &mut RSpiceApp, events: Vec<egui::Event>) {
    let _ = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0))),
            events,
            ..Default::default()
        },
        |ui| {
            let ctx = ui.ctx().clone();
            app.prepare_frame(&ctx);
            app.render_frame_chrome(ui);
            app.render_frame_dialogs(&ctx);
        },
    );
}

fn enter() -> egui::Event {
    egui::Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_op_amp_file_and_a_veriloga_file_join_the_project_through_one_sheet() {
    let folder = folder("one-sheet");
    let opamp = write(&folder, "opa_vendor.lib", OPAMP);
    let gain = write(&folder, "gain_stage.va", GAIN_STAGE);
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Models);
    script_next_choice(ScriptedChoice::ChoseSeveral(vec![opamp, gain]));

    app.execute_command_key(ModelsCommand::AddModelFile.key());
    let mut waited = 0;
    loop {
        frame(&ctx, &mut app, Vec::new());
        if app.state.models.model_files.is_read() {
            break;
        }
        waited += 1;
        assert!(waited < 600, "the files were never read");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        app.state
            .model
            .model_library_manager
            .get_library("opa_vendor")
            .is_none(),
        "nothing joins the project before Add"
    );

    frame(&ctx, &mut app, vec![enter()]);
    frame(&ctx, &mut app, Vec::new());
    std::fs::remove_dir_all(&folder).ok();

    assert!(
        !app.state.models.model_files.is_open(),
        "Add closed the sheet"
    );
    let library = app
        .state
        .model
        .model_library_manager
        .get_library("opa_vendor")
        .expect("the op-amp file joined the project");
    assert!(library.subcircuits.contains_key("OPA_FAST"));
    assert!(
        !library.subcircuits.contains_key("OPA_SEALED"),
        "an encrypted subcircuit is never read"
    );
    assert!(
        app.state.code.source_editing.veriloga.import_form.is_none(),
        "the Verilog-A file opened no second dialog"
    );
    let made = app
        .state
        .model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .find_map(|library| library.get_cell("gain_stage"))
        .and_then(|cell| cell.get_view("veriloga"))
        .map(|view| view.view_type);
    assert_eq!(
        made,
        Some(rspice_app_state::state::ViewType::VerilogA),
        "the Verilog-A module became a cell"
    );
    let said = app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .unwrap_or_default();
    assert!(
        said.starts_with("Added opa_vendor.lib. Imported gain_stage.va as "),
        "the status line says what was added and made: {said}"
    );
}
