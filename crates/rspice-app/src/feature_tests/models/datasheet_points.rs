//! Points read off a part's datasheet, given in the model editor's Datasheet
//! tab: drawn over the curves they are of, kept in the project with the
//! part, and taken back by Undo.

#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use rspice_app_state::state::TextSnapshot;
use rspice_app_state::state::model_library::ModelLibrary;
use rspice_app_state::workbench::workspace::Workspace;

use crate::feature_tests::replay::{PRIMARY, Replay};
use crate::workbench::RSpiceApp;

const CARD: &str = ".model 2N3904 NPN(IS=6.734f BF=416.4 VAF=74.03 IKF=66.78m ISE=6.734f \
                    NE=1.259 BR=0.7371 RB=10 RC=1)";

/// hFE against IC as a datasheet's plot gives it, IC in milliamps.
const HFE: &str = "Ic (mA), hFE\n0.1, 150\n1, 190\n10, 210\n50, 120\n";

/// The gain of a 2N3904 read off its datasheet, IC in milliamps.
const GAIN: &str = "Ic (mA), hFE\n0.1, 152\n0.3, 171\n1, 188\n3, 200\n10, 206\n30, 168\n\
                    60, 112\n100, 71\n";

/// A vendor's file holding the 2N3904, in a folder of its own which goes
/// when dropped.
struct Vendor {
    folder: PathBuf,
    file: PathBuf,
}

impl Vendor {
    fn new() -> Self {
        let folder =
            std::env::temp_dir().join(format!("rspice-datasheet-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("the folder is made");
        let file = folder.join("bipolar.lib");
        std::fs::write(&file, format!("* A vendor's bipolars.\n{CARD}\n"))
            .expect("the file is written");
        Self { folder, file }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.file).expect("the vendor's file reads")
    }
}

impl Drop for Vendor {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.folder).ok();
    }
}

/// The project reading the vendor's file, its 2N3904 in hand on the Models
/// page.
fn models_page(vendor: &Vendor) -> (Replay, String) {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    let manager = &mut state.model.model_library_manager;
    manager.clear();
    let library = manager
        .load_library_file(&vendor.file, None)
        .expect("the vendor's file reads");
    state.workbench.activate(Workspace::Models);
    state.models.workspace.selected = Some(format!("{library}\u{1f}2N3904"));
    replay.frames(Vec::new());
    (replay, library)
}

/// What the page paints once its curves are in.
fn settled(replay: &mut Replay) -> String {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        replay.frames(Vec::new());
        if !replay.app.state.models.curves_solving() {
            replay.frames(Vec::new());
        }
        if !replay.app.state.models.curves_solving() {
            return painted(replay);
        }
        assert!(Instant::now() < deadline, "the curves never came in");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn painted(replay: &mut Replay) -> String {
    fn collect(shape: &egui::epaint::Shape, painted: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                painted.push_str(&text.galley.job.text);
                painted.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, painted);
                }
            }
            _ => {}
        }
    }
    let mut painted = String::new();
    for clipped in &replay.frame(Vec::new()).shapes {
        collect(&clipped.shape, &mut painted);
    }
    painted
}

/// The Datasheet tab, its count after its name where the bench has points.
fn open_tab(replay: &mut Replay) {
    let shown = replay.frames(Vec::new());
    let tab = shown
        .iter()
        .find(|control| control.role == Role::Tab && control.label.starts_with("Datasheet"))
        .expect("the editor has the tab");
    replay.press_at(tab.center);
}

/// `name` picked from the list of curves.
fn choose_curve(replay: &mut Replay, name: &str) {
    replay.click("Bench", Role::ComboBox);
    replay.click(name, Role::ListBoxOption);
}

/// `text` pasted into the tab.
fn give(replay: &mut Replay, text: &str) {
    open_tab(replay);
    replay.frames(vec![egui::Event::Paste(text.to_owned())]);
}

/// A curve's bias and its points.
type Curve = (Option<f64>, Vec<(f64, f64)>);

/// The points of the model being edited, each curve with the bias `of`.
fn points(replay: &Replay, of: &str) -> Vec<Curve> {
    let edit = replay.app.state.models.workspace.editing.as_ref();
    let curves = edit.expect("a model is being edited").points.iter();
    curves
        .map(|curve| (curve.condition(of), curve.points.clone()))
        .collect()
}

fn library<'a>(app: &'a RSpiceApp, name: &str) -> &'a ModelLibrary {
    app.state
        .model
        .model_library_manager
        .get_library(name)
        .expect("the project holds the library")
}

/// The points the project keeps of the 2N3904 in `name`: how many curves,
/// and the points of the first.
fn kept(app: &RSpiceApp, name: &str) -> (usize, Vec<(f64, f64)>) {
    let curves = library(app, name).datasheet("2N3904");
    (
        curves.len(),
        curves
            .first()
            .map(|curve| curve.points.clone())
            .unwrap_or_default(),
    )
}

fn reopened(replay: &mut Replay, vendor: &Vendor) -> RSpiceApp {
    let path = vendor.folder.join("kept.rspiceproj");
    assert!(replay.app.state.save_project_to_path(&path));
    let mut opened = RSpiceApp::test_instance();
    assert!(opened.state.load_project_from_path(&path));
    opened
}

/// The copy of a 2N3904 in the project: an edit of its card draws the
/// original's curves too until it is saved; points pasted off the datasheet
/// are over its curves with their fit error, which an edit moves; and saved,
/// closed and opened, the project still has them.
#[test]
fn a_copy_edited_against_its_datasheet_keeps_the_points_in_the_project() {
    let vendor = Vendor::new();
    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    let before = settled(&mut replay);
    assert!(!before.contains("Original"), "nothing has changed yet");

    let retype = |replay: &mut Replay, from: &str, to: &str| {
        let edit = replay
            .app
            .state
            .models
            .workspace
            .editing
            .as_mut()
            .expect("the copy is open");
        edit.text = TextSnapshot::from(edit.text.to_string().replace(from, to));
    };
    retype(&mut replay, "BF=416.4", "BF=250");
    let edited = settled(&mut replay);
    assert!(
        edited.contains("Original"),
        "the curves as they were stand under the edited ones: {edited}"
    );

    give(&mut replay, HFE);
    let fit = |painted: &str| {
        painted
            .lines()
            .find(|line| line.contains("error "))
            .map(str::to_owned)
    };
    let first = settled(&mut replay);
    let first = fit(&first).unwrap_or_else(|| panic!("the legend gives the error: {first}"));
    retype(&mut replay, "BF=250", "BF=300");
    let second = fit(&settled(&mut replay)).expect("the legend still gives the error");
    assert_ne!(first, second, "an edit moves the fit error");

    replay.click("Save", Role::Button);
    let saved = settled(&mut replay);
    assert!(!saved.contains("Original"), "a saved model has no original");
    let points = vec![(0.1, 150.0), (1.0, 190.0), (10.0, 210.0), (50.0, 120.0)];
    assert_eq!(kept(&replay.app, "2N3904 project"), (1, points.clone()));

    let opened = reopened(&mut replay, &vendor);
    assert_eq!(kept(&opened, "2N3904 project"), (1, points));
    let mut replay = Replay::of(opened).sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Models);
    state.models.workspace.selected = Some("2N3904 project\u{1f}2N3904".to_owned());
    settled(&mut replay);
    choose_curve(&mut replay, "Current gain");
    let shown = settled(&mut replay);
    assert!(
        fit(&shown).is_some(),
        "the part's page draws them over its curves: {shown}"
    );
}

/// The points of a part in a vendor's file are kept in the project, with its
/// record of the file: the file is not written, reading it again loses none
/// of them, and Undo, in the editor before a save and in the project after
/// one, takes them back.
#[test]
fn points_of_a_linked_part_are_the_projects_and_undo_takes_them_back() {
    let vendor = Vendor::new();
    let file = vendor.text();
    let (mut replay, linked) = models_page(&vendor);
    replay.choose_command("Edit model");
    settled(&mut replay);
    let editing = |replay: &Replay| {
        let edit = replay.app.state.models.workspace.editing.as_ref();
        let edit = edit.expect("the part is open");
        (edit.points.len(), edit.unsaved())
    };

    give(&mut replay, HFE);
    assert_eq!(editing(&replay), (1, true));
    replay.click("Undo", Role::Button);
    assert_eq!(editing(&replay), (0, false), "Undo takes the import back");
    replay.click("Redo", Role::Button);
    assert_eq!(editing(&replay), (1, true));
    assert_eq!(kept(&replay.app, &linked).0, 0, "nothing is kept yet");

    replay.click("Save", Role::Button);
    assert_eq!(editing(&replay), (1, false));
    assert_eq!(kept(&replay.app, &linked).0, 1);
    assert_eq!(vendor.text(), file, "the vendor's file is as it was");

    replay
        .app
        .state
        .undo_project_design()
        .expect("Undo succeeds")
        .expect("the save is a step of the project's history");
    replay.frames(Vec::new());
    assert_eq!(kept(&replay.app, &linked).0, 0);
    assert_eq!(editing(&replay), (0, false), "the editor follows it");
    replay
        .app
        .state
        .redo_project_design()
        .expect("Redo succeeds")
        .expect("Redo has the save to put back");
    replay.frames(Vec::new());
    assert_eq!(editing(&replay), (1, false));

    let mut opened = reopened(&mut replay, &vendor);
    assert_eq!(kept(&opened, &linked).0, 1, "the project keeps them");
    let manager = &mut opened.state.model.model_library_manager;
    manager
        .copy_library_into_project(&linked)
        .expect("the file is copied into the project");
    assert_eq!(kept(&opened, &linked).0, 1, "and a copy of the file too");

    replay.click("Edit hFE: 150", Role::Button);
    replay.key(egui::Key::Escape, egui::Modifiers::NONE);
    replay.key(egui::Key::A, PRIMARY);
    replay.key(egui::Key::Delete, egui::Modifiers::NONE);
    assert_eq!(editing(&replay), (0, true));
    replay.click("Save", Role::Button);
    assert_eq!(kept(&replay.app, &linked).0, 0, "deleted points are gone");
}

/// Points typed into the empty row, a cell that is no number among them:
/// the others are the model's, the cell stays as it was typed with why, and
/// a save says what it leaves out. Each entry is a step Undo takes back.
#[test]
fn points_are_typed_into_the_table_and_a_cell_that_is_none_is_never_lost() {
    let vendor = Vendor::new();
    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    choose_curve(&mut replay, "Current gain");
    settled(&mut replay);
    open_tab(&mut replay);
    replay.click("Edit IC (A): ", Role::Button);
    let tab = |replay: &mut Replay| {
        replay.key(egui::Key::Tab, egui::Modifiers::NONE);
        replay.frames(Vec::new());
    };
    for cell in ["1m", "190", "3m", "n/a", "10m", "210"] {
        replay.type_text(cell);
        tab(&mut replay);
    }
    let typed = vec![(Some(25.0), vec![(1.0e-3, 190.0), (10.0e-3, 210.0)])];
    assert_eq!(points(&replay, "T"), typed);
    let said = settled(&mut replay);
    assert!(
        said.contains("\u{201c}n/a\u{201d} is not a number."),
        "{said}"
    );

    replay.click("Save", Role::Button);
    assert_eq!(kept(&replay.app, "2N3904 project").0, 1);
    let said = painted(&mut replay);
    assert!(
        said.contains("Row 2 of Current gain is not saved. \u{201c}n/a\u{201d} is not a number."),
        "the save says what it left out: {said}"
    );
    let edit = replay.app.state.models.workspace.editing.as_ref();
    assert!(edit.unwrap().unsaved(), "the cell is not let go unasked");

    replay.click("Undo", Role::Button);
    let last = vec![(Some(25.0), vec![(1.0e-3, 190.0)])];
    assert_eq!(points(&replay, "T"), last, "Undo takes back the last cell");
}

/// Two columns of numbers with no headings, pasted into a tab with no
/// points yet, are the bench's two quantities in the units the table shows.
/// A curve of a family waits in the table for its step, the keyboard in
/// the well it is typed into, and the line says so.
#[test]
fn two_bare_columns_pasted_into_an_empty_tab_land_and_a_familys_wait_for_its_step() {
    let vendor = Vendor::new();
    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    choose_curve(&mut replay, "Current gain");
    settled(&mut replay);
    give(&mut replay, "0.1\t152\n1\t188\n");
    let said = settled(&mut replay);
    assert_eq!(
        points(&replay, "T"),
        vec![(Some(25.0), vec![(0.1, 152.0), (1.0, 188.0)])],
        "the rows land: {said}"
    );
    assert!(
        said.contains("The points are over the curves of 2N3904."),
        "{said}"
    );

    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    choose_curve(&mut replay, "Output");
    settled(&mut replay);
    give(&mut replay, "1\t3.5m\n5\t3.8m\n");
    let said = settled(&mut replay);
    assert!(points(&replay, "IB").is_empty(), "no curve stands yet");
    assert!(
        said.contains(
            "The points are in the table but not yet over the curves. Give the IB this \
             curve was drawn at."
        ),
        "the line says what they wait for: {said}"
    );
    replay.type_text("20u");
    replay.key(egui::Key::Enter, egui::Modifiers::NONE);
    let said = settled(&mut replay);
    assert_eq!(
        points(&replay, "IB"),
        vec![(Some(20.0e-6), vec![(1.0, 3.5e-3), (5.0, 3.8e-3)])],
        "the IB typed straight after the paste stands the curve"
    );
    assert!(
        said.contains("The points are over the curves of 2N3904. Save the model to keep them.")
            && !said.contains("not yet over the curves"),
        "the line says the points stand, in place of what they waited for: {said}"
    );
}

/// Rows go between the table and the clipboard as a spreadsheet's do, and a
/// file whose headings do not say what its columns hold asks.
#[test]
fn rows_are_copied_and_pasted_and_unclear_columns_are_asked_about() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
    let vendor = Vendor::new();
    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    choose_curve(&mut replay, "Output");
    settled(&mut replay);
    // The headings name the family's steps, and two bare columns go after
    // the row the reader is on.
    give(
        &mut replay,
        "VCE (V)\t20 uA\t40 uA\n1\t3.5m\t7.2m\n5\t3.8m\t7.8m\n",
    );
    let family = points(&replay, "IB");
    assert_eq!(family.len(), 2);
    assert_eq!(
        family[0],
        (Some(20.0e-6), vec![(1.0, 3.5e-3), (5.0, 3.8e-3)])
    );
    replay.click("Edit IC (A): 7.2m", Role::Button);
    replay.frames(vec![egui::Event::Paste("2\t7.4m\n3\t7.6m\n".to_owned())]);
    assert_eq!(points(&replay, "IB")[1].1.len(), 4);
    let copied = {
        let output = replay.frame(vec![egui::Event::Copy]);
        let copied = output
            .platform_output
            .commands
            .iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            });
        copied.expect("the rows are copied")
    };
    assert_eq!(copied, "2\t7.4m\n3\t7.6m", "the rows pasted are selected");

    let csv = vendor.folder.join("hfe.csv");
    std::fs::write(
        &csv,
        "Collector current (mA),Typical,Maximum\n0.1,150,300\n1,190,360\n",
    )
    .expect("the table is written");
    script_next_choice(ScriptedChoice::Chose(csv));
    choose_curve(&mut replay, "Current gain");
    replay.click("Open CSV file\u{2026}", Role::Button);
    let asked = painted(&mut replay);
    assert!(
        asked.contains("Choose what each column of hfe.csv holds"),
        "{asked}"
    );
    assert_eq!(points(&replay, "T").len(), 2, "nothing is added yet");
    replay.click("Add points", Role::Button);
    let all = points(&replay, "T");
    assert_eq!(all[2], (Some(25.0), vec![(0.1, 150.0), (1.0, 190.0)]));
}

/// Add curve puts the keyboard in the new curve's first bias, and Tab goes on
/// through its biases to its points; a press on a point in the plot selects
/// its row, whichever tab is open.
#[test]
fn a_curve_is_added_from_the_keyboard_and_a_point_in_the_plot_finds_its_row() {
    let vendor = Vendor::new();
    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    choose_curve(&mut replay, "Output");
    settled(&mut replay);
    give(&mut replay, "VCE (V)\t20 uA\n1\t3.5m\n5\t3.8m\n");
    replay.click("Add curve", Role::Button);
    for typed in ["40u", "25", "1", "7.2m", "5", "7.8m"] {
        replay.type_text(typed);
        replay.key(egui::Key::Tab, egui::Modifiers::NONE);
        replay.frames(Vec::new());
    }
    let family = points(&replay, "IB");
    assert_eq!(family.len(), 2, "{family:?}");
    assert_eq!(
        family[1],
        (Some(40.0e-6), vec![(1.0, 7.2e-3), (5.0, 7.8e-3)])
    );
    assert_eq!(points(&replay, "T")[1].0, Some(25.0));
    settled(&mut replay);

    // The four points are the last rings drawn.
    let output = replay.frame(Vec::new());
    let rings = output
        .shapes
        .iter()
        .rev()
        .filter_map(|clipped| match &clipped.shape {
            egui::epaint::Shape::Circle(ring) => Some(ring.center),
            _ => None,
        });
    let highest = rings
        .take(4)
        .min_by(|left, right| left.y.total_cmp(&right.y))
        .expect("the points are drawn");
    replay.click("Text", Role::Tab);
    replay.press_at(highest);
    replay.frames(Vec::new());
    let output = replay.frame(vec![egui::Event::Copy]);
    let commands = &output.platform_output.commands;
    assert!(
        commands.contains(&egui::OutputCommand::CopyText("5\t7.8m".to_owned())),
        "the highest point's row is selected: {commands:?}"
    );
}

/// A symbol left open in Design is not in front while Models is: on a
/// part's Datasheet tab, Edit > Delete takes nothing out of the symbol's
/// selection, and Ctrl+V, as the browser delivers it, puts the rows into the
/// table and leaves no copy of the symbol's drawing floating in it.
#[test]
fn a_symbol_left_open_in_design_takes_no_keys_on_the_datasheet_tab() {
    use crate::workbench::app::project_transactions::open_new_project_dialog;
    use rspice_app_project::workbench::project::commands::ProjectCommand;
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let vendor = Vendor::new();
    let mut app = RSpiceApp::test_instance();
    open_new_project_dialog(&mut app.state);
    app.state.project.new_project.name = "untitled".to_owned();
    let params = app.state.project.new_project.params();
    app.state
        .create_new_project_with(&params)
        .expect("the default identity creates a project");
    app.state.project.new_project = Default::default();
    app.state.workbench.activate(Workspace::Design);
    let mut replay = Replay::of(app).sized(egui::vec2(1600.0, 900.0));
    replay.frames(Vec::new());
    replay
        .app
        .execute_command_key(ProjectCommand::CreateSymbol.key());
    replay.frames(Vec::new());
    replay.app.execute_command_key(ids::SELECT_ALL);
    replay.app.execute_command_key(ids::COPY);
    replay.frames(Vec::new());
    let symbol = replay.app.state.model.workspace.content.active_view.clone();
    let selected = replay.app.state.design.symbol.editor.effective_selection();
    assert!(!selected.is_empty(), "the symbol's drawing is selected");
    let drawn = |replay: &Replay| {
        replay
            .app
            .state
            .model
            .load_symbol_document(&symbol)
            .expect("the symbol loads")
    };
    let before = drawn(&replay);

    let state = &mut replay.app.state;
    let library = state
        .model
        .model_library_manager
        .load_library_file(&vendor.file, None)
        .expect("the vendor's file reads");
    state.workbench.activate(Workspace::Models);
    state.models.workspace.selected = Some(format!("{library}\u{1f}2N3904"));
    replay.frames(Vec::new());
    replay.choose_command("Edit model");
    settled(&mut replay);
    open_tab(&mut replay);

    replay.app.execute_command_key(ids::DELETE);
    replay.frames(Vec::new());
    assert_eq!(drawn(&replay), before, "Delete leaves the symbol alone");

    replay.frames(vec![
        egui::Event::Key {
            key: egui::Key::V,
            physical_key: Some(egui::Key::V),
            pressed: true,
            repeat: false,
            modifiers: PRIMARY,
        },
        egui::Event::Paste("Ic (mA), hFE\n1, 190\n10, 210\n".to_owned()),
    ]);
    let curves = points(&replay, "T");
    assert_eq!(curves.len(), 1, "{curves:?}");
    assert_eq!(curves[0].1.len(), 2, "both rows are in the table");
    assert_eq!(drawn(&replay), before, "Ctrl+V leaves the symbol alone");
    let carried = replay.app.state.design.symbol.editor.carry.is_some();
    assert!(!carried, "no copy of the symbol's drawing floats in it");
}

/// The text of the model being edited, and how many steps Undo has.
fn edited(replay: &Replay) -> (String, usize) {
    let edit = replay.app.state.models.workspace.editing.as_ref();
    let edit = edit.expect("a model is being edited");
    (edit.text.to_string(), edit.undo.len())
}

/// Whether a button named `label` is on the page.
fn has_button(shown: &[crate::feature_tests::replay::Control], label: &str) -> bool {
    shown
        .iter()
        .any(|control| control.role == Role::Button && control.label == label)
}

/// What the page paints once a fit under way has its answer.
fn fitted(replay: &mut Replay) -> String {
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let shown = replay.frames(Vec::new());
        if !has_button(&shown, "Stop") {
            return settled(replay);
        }
        assert!(Instant::now() < deadline, "the fit never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Fit on the points read off a datasheet: the values it finds are written
/// into the card, to four figures, as one step Undo takes back, and the
/// status line names them with the error before and after. Stopped while it
/// runs, it leaves the model as it was.
#[test]
fn a_fit_writes_its_values_as_one_step_and_a_stopped_one_leaves_the_model() {
    let vendor = Vendor::new();
    let (mut replay, _) = models_page(&vendor);
    replay.click("Edit a copy in this project", Role::Button);
    settled(&mut replay);
    give(&mut replay, GAIN);
    settled(&mut replay);
    let (before, steps) = edited(&replay);

    replay.click("Fit", Role::Button);
    assert!(
        has_button(&replay.frames(Vec::new()), "Stop"),
        "Fit reads Stop while it runs"
    );
    replay.click("Stop", Role::Button);
    let stopped = settled(&mut replay);
    assert_eq!(
        edited(&replay),
        (before.clone(), steps),
        "Stop puts back what was there"
    );
    assert!(
        stopped.contains("Fit was stopped, and the model is as it was."),
        "the status line says so: {stopped}"
    );

    replay.click("Fit", Role::Button);
    let running = painted(&mut replay);
    assert!(
        running.contains("Fit is adjusting BF") && !running.contains("Fit was stopped"),
        "a fit under way says so in place of the last one's line: {running}"
    );
    let said = fitted(&mut replay);
    let (after, now) = edited(&replay);
    assert_eq!(now, steps + 1, "the fit is one step: {said}");
    let line = said
        .lines()
        .find(|line| line.starts_with("Fit changed"))
        .unwrap_or_else(|| panic!("the status line says what Fit changed: {said}"));
    assert!(
        line.contains("BF") && line.contains("the error fell from"),
        "it names the parameters and the error before and after: {line}"
    );
    let gain = after
        .split([' ', '(', ')'])
        .find_map(|word| word.strip_prefix("BF="))
        .expect("the card writes BF");
    let figures = gain.chars().filter(char::is_ascii_digit).count();
    assert!(
        gain != "416.4" && figures <= 4,
        "BF is written to four figures: {after}"
    );
    replay.click("Undo", Role::Button);
    assert_eq!(edited(&replay).0, before, "Undo takes the fit back");
}
