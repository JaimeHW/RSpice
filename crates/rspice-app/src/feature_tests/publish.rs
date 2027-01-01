//! The published page made from the open project: what its list offers, what
//! the page holds, and the project file that goes with it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rspice_app_publish::{
    Built, Capture, Choices, Contents, EntryKind, EntryState, Outline, Progress, Reads,
};
use rspice_app_results::workbench::documents::result_document::working_view;
use rspice_app_runs::simulation::controller::test_execution::{
    plot_every_signal, run_manual_deck_in,
};
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::AnalysisResultPayload;
use rspice_app_state::workbench::examples::{EXAMPLES, Example};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_publication::format::{
    BasedOn, Block, Cell, Colour, Content, Data, Events, Figure, Rows, Strips,
};
use rspice_publication::{Packed, check, pack};
use rspice_results::result_presentation::{AnalysisPresentationKey, SourceWaveformPresentationKey};
use rspice_results::waveform::SharedWaveformValues;

use super::results::result_import_adapters::apply_imported_result_dataset;
use crate::workbench::app::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use crate::workbench::app_state::AppState;
use crate::workbench::session::project_transactions::create_example_project;

/// What `work` comes to. Only a browser makes it wait, to draw.
fn now<T>(work: impl Future<Output = T>) -> T {
    let mut waits = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(work).poll(&mut waits) {
        std::task::Poll::Ready(done) => done,
        std::task::Poll::Pending => panic!("the work waits for something"),
    }
}

/// What a page is made from.
fn contents(state: &AppState) -> Contents {
    let reads = Reads {
        project: state,
        results: &*state.results,
        labels: Default::default(),
    };
    let capture = Capture::of(reads).expect("the project is read");
    // The rest runs away from the application, as it does in RSpice.
    std::thread::spawn(move || now(capture.open(&Progress::default())))
        .join()
        .expect("the reading ends")
        .expect("the project opens for its page")
}

/// The page of everything `contents` ticks by itself, and what the server
/// reads of it.
fn publish(contents: Contents, change: impl FnOnce(&mut Choices)) -> Built {
    let mut choices = contents.choices();
    assert_eq!(choices.author, "", "nothing in a project says who wrote it");
    choices.author = "R. Reader".to_owned();
    change(&mut choices);
    let progress = Progress::default();
    let built = now(contents.build(&choices, None, &progress)).expect("the page is made");
    check::check(&built.packed.page).expect("the server takes the page");
    assert_eq!(
        pack::read(&built.packed.description).expect("the description reads back"),
        built.packed.page
    );
    assert!(progress.fraction() > 0.99, "{}", progress.fraction());
    let counted: u64 = built.bytes.values().sum();
    assert!(counted <= built.packed.size(), "{:?}", built.bytes);
    built
}

fn numbers(packed: &Packed, blocks: &[Block], length: u32) -> Vec<f64> {
    let mut left = length as usize;
    let mut values = Vec::new();
    for block in blocks {
        let bytes = packed.file(block.file).expect("the block is there");
        let count = left.min(rspice_publication::format::BLOCK as usize);
        let at = block.at as usize;
        values.extend(
            bytes[at..at + 8 * count]
                .chunks_exact(8)
                .map(|bytes| f64::from_le_bytes(bytes.try_into().expect("eight bytes"))),
        );
        left -= count;
    }
    assert_eq!(left, 0);
    values
}

fn x_of(packed: &Packed, data: &Data) -> Vec<f64> {
    numbers(packed, &data.x, data.length)
}

fn column(packed: &Packed, data: &Data, column: u32) -> Vec<f64> {
    numbers(packed, &data.columns[column as usize], data.length)
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|value| value.to_bits()).collect()
}

fn text(packed: &Packed, name: &str) -> Option<String> {
    let entry = packed.page.texts.iter().find(|entry| entry.name == name)?;
    let bytes = packed.file(entry.file?)?;
    Some(String::from_utf8(bytes).expect("a text"))
}

fn strips(built: &Built, result: usize) -> &Strips {
    let figures = &built.packed.page.results[result].figures;
    figures
        .iter()
        .find_map(|figure| match &figure.content {
            Content::Strips(strips) => Some(strips),
            _ => None,
        })
        .unwrap_or_else(|| {
            let names: Vec<_> = figures.iter().map(|figure| &figure.name).collect();
            panic!("a graph among {names:?}")
        })
}

fn entry<'a>(outline: &'a Outline, name: &str) -> &'a rspice_app_publish::Entry {
    let mut entries = outline.entries.iter();
    entries.find(|entry| entry.name == name).unwrap_or_else(|| {
        let names: Vec<&str> = outline.entries.iter().map(|e| e.name.as_str()).collect();
        panic!("{name} among {names:?}")
    })
}

/// The project file on the page, opened in RSpice.
fn reopened(built: &Built, name: &str) -> (RSpiceApp, String) {
    let index = built.packed.page.project.expect("the page has a project");
    let bytes = built.packed.file(index).expect("the project unpacks");
    let folder = folder(name);
    let path = folder.join("downloaded.rspiceproj");
    std::fs::write(&path, &bytes).expect("the download is written");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(&path), "{name} opens");
    let _ = std::fs::remove_dir_all(folder);
    (app, String::from_utf8(bytes).expect("a project is text"))
}

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("rspice_publish_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("a folder");
    folder
}

/// Nothing of this computer is in a project another person opens.
fn assert_names_no_folder(project: &str) {
    let here = std::env::temp_dir();
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"));
    for place in [Some(here.display().to_string()), home.ok()] {
        let Some(place) = place.filter(|place| place.len() > 3) else {
            continue;
        };
        let place = place.trim_end_matches(['/', '\\']).to_owned();
        for spelled in [
            place.clone(),
            place.replace('\\', "\\\\"),
            place.replace('\\', "/"),
        ] {
            assert!(!project.contains(&spelled), "{spelled} is in the project");
        }
    }
}

/// An example as a project, after a run of its own plan.
fn solved(example: Example) -> User {
    let mut app = RSpiceApp::test_instance();
    create_example_project(&mut app.state, example).expect("the example opens as a project");
    let mut user = User::new(app);
    run(&mut user);
    user
}

fn run(user: &mut User) {
    let before = user.app.state.model.simulation.retained.runs.len();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.wait_for("the run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before && !simulation.execution.has_active_execution()
    });
}

/// A project that is the deck `source`, with a run of it.
fn deck_project(source: &str, name: &str) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.open_test_deck(source.to_owned(), None, name));
    let run = plot_every_signal(run_manual_deck_in(&mut app.state, source));
    app.state.model.simulation.retained.runs = vec![run].into();
    assert!(app.state.model.simulation.select_run(0));
    app
}

/// Writes a page where the page's own program can be tried on it.
fn keep(built: &Built, name: &str) {
    let Ok(place) = std::env::var("RSPICE_PAGES_TO") else {
        return;
    };
    let folder = Path::new(&place).join(name);
    std::fs::create_dir_all(&folder).expect("a folder for the page");
    std::fs::write(folder.join("page.json.gz"), &built.packed.description).expect("written");
    for (index, part) in built.packed.parts.iter().enumerate() {
        std::fs::write(folder.join(format!("part-{index}")), part).expect("written");
    }
}

/// The project on a page, published again, has the graphs and the values of
/// the page: what was left out of it is nothing that the page shows.
fn assert_same_results(built: &Built, app: RSpiceApp, name: &str) {
    let mut user = User::new(app);
    show_results(&mut user);
    let again = publish(contents(&user.app.state), |_| {});
    let (one, other) = (&built.packed, &again.packed);
    assert_eq!(one.page.results.len(), other.page.results.len(), "{name}");
    for (result, same) in one.page.results.iter().zip(&other.page.results) {
        assert_eq!(result.values, same.values, "{name}");
        assert_eq!(result.figures.len(), same.figures.len(), "{name}");
        for (figure, same) in result.figures.iter().zip(&same.figures) {
            let (figure, samples) = drawn(one, figure);
            let (same, same_samples) = drawn(other, same);
            assert_eq!(figure, same, "{name}");
            assert!(samples == same_samples, "{name}: {} differs", figure.name);
        }
    }
}

/// A figure and the bytes it draws, wherever in the page they are.
fn drawn(packed: &Packed, figure: &Figure) -> (Figure, Vec<Vec<u8>>) {
    let mut figure = figure.clone();
    let bytes = |values: Vec<f64>| {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    let file = |file: u32| packed.file(file).expect("the file is there");
    let mut samples = Vec::new();
    if let Content::Strips(strips) = &mut figure.content {
        let data = std::mem::take(&mut strips.data);
        for strip in &mut strips.strips {
            for run in strip.traces.iter_mut().flat_map(|trace| &mut trace.runs) {
                let held = &data[run.data as usize];
                samples.push(bytes(x_of(packed, held)));
                samples.push(bytes(column(packed, held, run.y)));
                (run.data, run.y) = (0, 0);
            }
            for lane in &mut strip.lanes {
                samples.push(file(lane.events));
                lane.events = 0;
                // A lane is coloured by its place among all signals.
                lane.colour = Colour([0; 3]);
            }
        }
    } else {
        let mut files = Vec::new();
        files_of(
            &serde_json::to_value(&figure).expect("a figure is written"),
            &mut files,
        );
        samples.extend(files.into_iter().map(file));
    }
    (figure, samples)
}

/// The files that `value`, a part of a page, names.
fn files_of(value: &serde_json::Value, files: &mut Vec<u32>) {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                match field.as_u64() {
                    Some(file) if name == "file" => {
                        files.push(u32::try_from(file).expect("a file"));
                    }
                    _ => files_of(field, files),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| files_of(item, files)),
        _ => {}
    }
}

/// Opens Results, which keeps in the project what it shows once the run is
/// read.
fn show_results(user: &mut User) {
    user.app.state.workbench.activate(Workspace::Results);
    for _ in 0..3 {
        user.frame(Vec::new());
        working_view::settle(&mut user.app.state.results_parts());
    }
}

/// Every example is a page: its schematic, each result, the netlist, a
/// project and a picture, and the curves are the run's own samples.
#[test]
fn every_example_becomes_a_page_with_the_samples_of_its_run() {
    for example in EXAMPLES {
        let user = solved(example);
        let state = &user.app.state;
        let contents = contents(state);
        let outline = contents.outline(&contents.choices());
        assert_eq!(entry(&outline, "Schematic").about, "1 sheet");
        for held in &outline.entries {
            match held.kind {
                EntryKind::Notes => {}
                _ => assert_eq!(held.state, EntryState::Ready, "{}: {held:?}", example.name),
            }
        }
        let built = publish(contents, |_| {});
        assert_eq!(built.left_out, [], "{}", example.name);
        let page = &built.packed.page;
        assert_eq!(page.title, example.name);
        assert_eq!(page.sheets.len(), 1);
        assert_eq!(page.opens.sheet, Some(0));
        let netlist = text(&built.packed, "Netlist").expect("the netlist is a text");
        assert!(netlist.contains(".end"), "{netlist}");
        let picture = built
            .packed
            .file(page.card.expect("a picture"))
            .expect("it");
        assert_eq!(&picture[1..4], b"PNG");
        assert_eq!(
            &picture[16..24],
            [0, 0, 4, 176, 0, 0, 2, 118],
            "1200 by 630"
        );

        let run = &state.model.simulation.retained.runs[0];
        assert_eq!(page.results.len(), run.analyses.len());
        for (index, analysis) in run.analyses.iter().enumerate() {
            if analysis.dc_op.is_some() {
                continue;
            }
            let strips = strips(&built, index);
            let mut compared = 0;
            for trace in strips.strips.iter().flat_map(|strip| &strip.traces) {
                let [drawn] = trace.runs.as_slice() else {
                    panic!("{} is drawn once", trace.name);
                };
                let data = &strips.data[drawn.data as usize];
                let y = bits(&column(&built.packed, data, drawn.y));
                let x = bits(&x_of(&built.packed, data));
                assert!(
                    analysis.waveforms.iter().any(|wave| {
                        bits(&wave.y.read_whole().expect("kept")) == y
                            && bits(&wave.x.read_whole().expect("kept")) == x
                    }),
                    "{}: {} is no signal of the run",
                    example.name,
                    trace.name
                );
                compared += 1;
            }
            assert!(compared > 0, "{}: a graph has curves", example.name);
        }
        let (app, project) = reopened(&built, "example");
        assert_names_no_folder(&project);
        let again = &app.state.model.simulation.retained.runs[0];
        assert_eq!(again.analyses.len(), run.analyses.len());
        assert_same_results(&built, app, example.name);
        keep(&built, &example.name.to_lowercase().replace(' ', "-"));
    }
}

/// The voltages, currents and powers in the table are the solved ones, and
/// they are written on the schematic.
#[test]
fn an_operating_point_is_a_table_of_parts_with_the_solved_values() {
    let user = solved(EXAMPLES[1]);
    let built = publish(contents(&user.app.state), |_| {});
    let result = &built.packed.page.results[0];
    let figure = &result.figures[0];
    let Content::Table(table) = &figure.content else {
        panic!("an operating point is a table");
    };
    let Rows::Here(rows) = &table.rows else {
        panic!("a short table is on the page");
    };
    let column = |name: &str| {
        let mut columns = table.columns.iter();
        columns
            .position(|column| column.name == name)
            .unwrap_or_else(|| panic!("a column {name}: {:?}", table.columns))
    };
    // 5 V over two resistors of 10 k: 2.5 V over each, and 250 uA out of the
    // supply's plus pin, which SPICE counts as negative.
    let value = |part: &str, name: &str| -> Option<f64> {
        let mut rows = rows.iter();
        let row = rows
            .find(|row| row.part == part)
            .unwrap_or_else(|| panic!("{part} is in the table"));
        match &row.cells[column(name)] {
            Cell::Number(value) | Cell::WithUnit(value, _) | Cell::Sorted(_, value) => Some(*value),
            Cell::Text(_) | Cell::None(()) => None,
        }
    };
    for (part, volts) in [("R1", 2.5), ("R2", 2.5), ("VCC", 5.0)] {
        let shown = value(part, "Voltage").expect("a voltage");
        assert!((shown - volts).abs() < 1e-6, "{part}: {shown} V");
    }
    let shown = value("VCC", "Current").expect("a current");
    assert!((shown + 250e-6).abs() < 1e-9, "{shown} A");
    // Each part's nets are in the order that its line of the netlist has.
    let netlist = text(&built.packed, "Netlist").expect("the netlist");
    for row in rows {
        let line = netlist
            .lines()
            .find(|line| line.split_whitespace().next() == Some(row.part.as_str()))
            .unwrap_or_else(|| panic!("{} is in {netlist}", row.part));
        let nets: Vec<&str> = line.split_whitespace().skip(1).take(2).collect();
        let Cell::Text(shown) = &row.cells[column("Connected to")] else {
            panic!("{} is connected", row.part);
        };
        assert_eq!(*shown, nets.join(", "), "{line}");
    }
    let written = &figure.on_circuit.notes;
    assert!(
        written.iter().any(|note| note.text.contains("2.5")),
        "{written:?}"
    );
}

/// A drawing used in more than one place is one sheet with a copy for each
/// place, and every copy says what its nets are called in full.
#[test]
fn a_block_used_twice_is_one_sheet_with_two_copies() {
    let reference = crate::workbench::examples::hierarchy_reference::build();
    let contents = contents(&reference.state);
    let outline = contents.outline(&contents.choices());
    let schematic = entry(&outline, "Schematic");
    let built = publish(contents, |_| {});
    let page = &built.packed.page;
    assert_eq!(schematic.parts.len(), page.sheets.len());
    let paths = |cell: &str| -> Vec<Vec<&str>> {
        let sheets = page.sheets.iter().filter(|sheet| sheet.name == cell);
        sheets
            .map(|sheet| sheet.copies.iter().map(|copy| copy.path.as_str()).collect())
            .collect()
    };
    assert_eq!(paths("top"), [[""]]);
    // One cell name in two libraries is two drawings.
    assert_eq!(paths("filter (XF1)"), [["XF1."]]);
    assert_eq!(paths("filter (XF2)"), [["XF2."]]);
    let amp: Vec<_> = page
        .sheets
        .iter()
        .filter(|sheet| sheet.copies.len() == 2)
        .collect();
    assert_eq!(amp.len(), 2, "the amplifier has two sheets");
    for sheet in amp {
        assert_eq!(sheet.depth, 1);
        let paths: Vec<&str> = sheet.copies.iter().map(|copy| copy.path.as_str()).collect();
        assert_eq!(paths, ["X1.", "X2."]);
        let grounds = |copy: &rspice_publication::format::Copy| {
            copy.nets.values().any(|full| full == "0") || copy.nets.is_empty()
        };
        assert!(sheet.copies.iter().all(grounds), "{:?}", sheet.copies);
    }
    keep(&built, "blocks");
}

/// The project file cannot leave out a drawing, so the author hears of one
/// that is not on the page.
#[test]
fn a_drawing_that_the_circuit_does_not_use_is_named() {
    let mut reference = crate::workbench::examples::hierarchy_reference::build();
    let state_of_file = |state: &AppState| {
        let contents = contents(state);
        let outline = contents.outline(&contents.choices());
        entry(&outline, "Project file, to open in RSpice")
            .state
            .clone()
    };
    assert_eq!(state_of_file(&reference.state), EntryState::Ready);
    let schematic = &mut reference.state.model.schematic;
    let filter = &reference.user_filter;
    schematic.remove_master_placements(&filter.library, &filter.cell, None);
    reference.state.sync_active_schematic_to_workspace();
    assert_eq!(
        state_of_file(&reference.state),
        EntryState::Warning("Also holds filter, which the circuit does not use".to_owned())
    );
}

const STEPS: usize = 200;

/// Two hundred steps are two hundred curves, each with its name and its own
/// samples, and the measured value of the stepped run is a range.
#[test]
fn a_run_of_two_hundred_steps_shows_every_step_by_name() {
    let deck = "* stepped filter\n.param r=1k\nV1 in 0 PULSE(0 1 1u 10n 10n 50u 100u)\n\
         R1 in out {r}\nC1 out 0 1n\n.tran 0.5u 20u\n.step param r 1k 200k 1k\n\
         .meas tran half find V(out) at=10u\n.end\n";
    let app = deck_project(deck, "stepped.cir");
    let state = &app.state;
    let built = publish(contents(state), |_| {});
    let page = &built.packed.page;
    assert!(page.sheets.is_empty(), "a deck has no schematic");
    assert_eq!(page.results.len(), 1, "a stepped run is one result");
    let strips = strips(&built, 0);
    let output = strips
        .strips
        .iter()
        .flat_map(|strip| &strip.traces)
        .find(|trace| trace.name.to_lowercase().contains("out"))
        .expect("the output is drawn");
    assert_eq!(output.runs.len(), STEPS);
    let run = &state.model.simulation.retained.runs[0];
    let members: Vec<_> = (run.analyses.iter())
        .filter(|analysis| !analysis.waveforms.is_empty())
        .collect();
    assert_eq!(members.len(), STEPS);
    for (step, (drawn, member)) in output.runs.iter().zip(&members).enumerate() {
        assert!(
            drawn.name.ends_with(&format!("={}k", step + 1)),
            "step {step} is called {}",
            drawn.name
        );
        let data = &strips.data[drawn.data as usize];
        let y = column(&built.packed, data, drawn.y);
        assert!(
            member
                .waveforms
                .iter()
                .any(|wave| bits(&wave.y.read_whole().expect("kept")) == bits(&y)),
            "step {step} has the samples of its own run"
        );
    }
    // The first step settles in 10 us and the last one hardly starts.
    let [half] = page.results[0].values.as_slice() else {
        panic!("one value over every step: {:?}", page.results[0].values);
    };
    assert!(half.name.eq_ignore_ascii_case("half"), "{}", half.name);
    let (least, most) = half.value.split_once(" to ").expect("a range");
    assert!(
        least.contains("mV") && most.ends_with('V'),
        "{}",
        half.value
    );
    let (app, project) = reopened(&built, "stepped");
    assert_names_no_folder(&project);
    let again = &app.state.model.simulation.retained.runs[0];
    assert_eq!(again.analyses.len(), run.analyses.len());
    assert!(text(&built.packed, "stepped.cir").is_some());
    keep(&built, "stepped-filter");
}

/// One deck for each group of analyses, under the name of its page.
const DECKS: [(&str, &str); 7] = [
    (
        "low-pass",
        "* low-pass\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nC1 out 0 1n\n.op\n.dc V1 0 5 0.5\n\
         .ac dec 20 1k 10meg\n.noise v(out) V1 dec 10 1k 10meg\n.tf v(out) V1\n\
         .sens v(out)\n.pz in 0 out 0 vol pz\n.end\n",
    ),
    (
        "sine",
        "* sine\nV1 in 0 SIN(0 1 1k)\nR1 in out 1k\nD1 out 0 dmod\n.model dmod D(IS=1e-14)\n\
         .tran 2u 4m\n.four 1k V(out)\n.end\n",
    ),
    (
        "loop",
        "* single-pole loop\ne1 eo 0 ctrl 0 -1000\nvprobe eo x 0\nr1 x ctrl 1k\n\
         c1 ctrl 0 159.154943091895n\n.stb dec 20 10 10meg probe=vprobe\n.end\n",
    ),
    (
        "two-port",
        "* two ports\nV1 in 0 dc 0 ac 1 portnum 1 z0 50\nV2 out 0 dc 0 ac 1 portnum 2 z0 50\n\
         R1 in out 100\nC1 out 0 10p\n.sp dec 10 1meg 1g\n.end\n",
    ),
    (
        "periodic",
        "* driven filter\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n\
         .pss fund=1Meg points=128 harms=8\n.pac dec 5 1k 10Meg input=V1 out=out\n\
         .pnoise dec 5 1 1Meg out=out\n.pxf dec 5 1k 10Meg input=V1 out=out outsideband=1\n.end\n",
    ),
    (
        "two-tones",
        "* driven divider\nV1 in 0 SIN(1 .1 1k)\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 100n\n\
         .QPSS 1k 1.4142135623730951k HARMS=1\n\
         .QPAC LIN 2 10 100 SOURCE=V1 OUT=V(out) INLATTICE=(0,0) OUTLATTICE=(0,0)\n\
         .QPXF LIN 2 10 100 SOURCES=(V1) OUT=V(out) INLATTICES=((0,0)) OUTLATTICE=(0,0)\n\
         .QPNOISE LIN 2 10 100 OUT=V(out) OUTLATTICE=(0,0)\n.end\n",
    ),
    (
        "temperatures",
        "* temperatures\nV1 in 0 DC 5\nR1 in out 1k TC1=1e-3\nR2 out 0 1k\n.dc V1 0 5 0.5\n\
         .temp 25 125\n.end\n",
    ),
];

/// Every analysis has something to show, and nothing of it is left out.
#[test]
fn every_analysis_a_deck_runs_is_a_result_on_the_page() {
    for (name, deck) in DECKS {
        let app = deck_project(deck, &format!("{name}.cir"));
        let run = &app.state.model.simulation.retained.runs[0];
        let contents = contents(&app.state);
        let outline = contents.outline(&contents.choices());
        let results: Vec<_> = (outline.entries.iter())
            .filter(|entry| entry.kind == EntryKind::Result)
            .collect();
        let kinds: Vec<_> = (run.analyses.iter())
            .map(|analysis| analysis.analysis_type)
            .collect();
        for result in &results {
            assert_eq!(result.state, EntryState::Ready, "{name}: {result:?}");
        }
        let built = publish(contents, |_| {});
        assert_eq!(built.packed.page.title, name);
        assert_eq!(built.left_out, [], "{name}");
        let page = &built.packed.page;
        assert_eq!(page.results.len(), results.len(), "{name}: {kinds:?}");
        let ready: usize = results.iter().map(|result| result.parts.len()).sum();
        let drawn: usize = page.results.iter().map(|result| result.figures.len()).sum();
        assert!(drawn >= ready, "{name}: {drawn} figures of {ready} views");
        if name != "temperatures" {
            assert_eq!(results.len(), kinds.len(), "{name}: {kinds:?}");
        }
        // The names that the simulator gives its own values are not for readers.
        for value in page.results.iter().flat_map(|result| &result.values) {
            assert!(!value.name.contains('_'), "{name}: {}", value.name);
        }
        if name == "low-pass" {
            check_low_pass(&built);
        }
        if name == "two-port" {
            let mut figures = page.results.iter().flat_map(|result| &result.figures);
            let reference = figures.find_map(|figure| match &figure.content {
                Content::Plane(plane) => plane.reference,
                _ => None,
            });
            assert_eq!(reference, Some(50.0));
        }
        keep(&built, name);
        assert_eq!(built.not_in_project, [], "{name}");
        let (app, project) = reopened(&built, name);
        assert_names_no_folder(&project);
        let again = &app.state.model.simulation.retained.runs[0];
        assert_eq!(again.analyses.len(), run.analyses.len(), "{name}");
        assert_same_results(&built, app, name);
    }
}

/// A deck with a node called `secret` that is not shown, the nodes that are,
/// and a formula over one more that is hidden.
const HIDDEN: [(&str, &str, &[&str], Option<&str>); 5] = [
    (
        "hidden-transient",
        "* hidden\nV1 in 0 PULSE(0 1 1u 10n 10n 5u 10u)\nR1 in out 1k\nC1 out 0 1n\n\
         V2 base 0 SIN(0 2 210k)\nR2 base 0 1k\nV3 secret 0 SIN(0 3.7 310k)\nR3 secret 0 1k\n\
         .tran 50n 20u\n.end\n",
        &["in", "out"],
        Some("V(base)*2"),
    ),
    (
        "hidden-steps",
        "* hidden\n.param r=1k\nV1 in 0 PULSE(0 1 1u 10n 10n 5u 10u)\nR1 in out {r}\n\
         C1 out 0 1n\nR2 in secret {r}\nC2 secret 0 3.3n\n.tran 50n 20u\n\
         .step param r 1k 3k 1k\n.end\n",
        &["out"],
        None,
    ),
    (
        "hidden-sweep",
        "* hidden\nV1 in 0 1\nV2 b 0 1\nR1 in out 1k\nR2 out b 1.7k\nR3 in base 1k\n\
         R4 base 0 1.3k\nR5 in secret 1k\nR6 secret b 2.9k\n.dc V1 0 5 0.3 V2 0 1 0.5\n.end\n",
        &["out"],
        None,
    ),
    (
        "hidden-response",
        "* hidden\nV1 in 0 AC 1\nR1 in out 1k\nC1 out 0 1n\nR2 in base 1k\nC2 base 0 2.2n\n\
         R3 in secret 1k\nC3 secret 0 3.3n\n.ac dec 10 1k 10meg\n.end\n",
        &["out"],
        Some("V(base)*2"),
    ),
    (
        "hidden-logic",
        "* hidden\nV1 a 0 PULSE(0 5 0 1n 1n 4n 10n)\nV2 b 0 PULSE(0 5 2n 1n 1n 3.3n 7n)\n\
         abr [a b] [en secret] adc\n.model adc adc_bridge(in_low=1 in_high=2)\n\
         ainv en q inv\n.model inv d_inverter\n.tran 0.1n 20n\n.end\n",
        &["q"],
        None,
    ),
];

/// Whether `column` is a signal of the node `node`.
fn is_of(column: &str, node: &str) -> bool {
    let mut words = column.split(|c: char| !c.is_alphanumeric());
    words.any(|word| word.eq_ignore_ascii_case(node))
}

/// A signal that is hidden in Results is in no form in the project on the
/// page, unless something on the page is worked out of it, and the graphs of
/// that project are the ones of the page.
#[test]
fn a_hidden_signal_is_not_in_the_project_on_the_page() {
    for (name, deck, shown, formula) in HIDDEN {
        let mut user = User::new(deck_project(deck, &format!("{name}.cir")));
        show_results(&mut user);
        let state = &mut user.app.state;
        let run = &state.model.simulation.retained.runs[0];
        let results = &mut state.results.results;
        for analysis in &run.analyses {
            let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
            let mut columns: Vec<String> = (analysis.waveforms.iter())
                .map(|column| column.name.clone())
                .collect();
            if let Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) =
                &analysis.result_payload
            {
                let nets = digital_traces.iter();
                columns.extend(nets.map(|trace| format!("D({})", trace.node_name)));
            }
            for column in columns {
                let is_shown = shown.iter().any(|node| is_of(&column, node));
                (results.session.waveform_visibility).set(
                    SourceWaveformPresentationKey::new(key, column),
                    Some(is_shown),
                );
            }
        }
        if let Some(formula) = formula {
            let key = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
            results
                .add_expression_trace(&state.model.simulation, key, formula.to_owned())
                .expect("the formula is drawn");
        }
        show_results(&mut user);

        let contents = contents(&user.app.state);
        let outline = contents.outline(&contents.choices());
        let parts = outline.entries.iter().flat_map(|entry| &entry.parts);
        let named: Vec<&String> = parts.flat_map(|part| &part.signals).collect();
        for node in shown {
            assert!(named.iter().any(|name| is_of(name, node)), "{named:?}");
        }
        assert!(!named.iter().any(|name| is_of(name, "secret")), "{named:?}");
        if let Some(formula) = formula {
            assert!(named.iter().any(|name| *name == formula), "{named:?}");
        }

        let built = publish(contents, |_| {});
        assert_eq!(built.left_out, [], "{name}");
        assert_eq!(built.not_in_project, [], "{name}");
        let (app, project) = reopened(&built, name);
        let names = project.to_ascii_lowercase();
        for form in ["v(secret)", "d(secret)", "\"secret\"", "i(v3)"] {
            assert!(!names.contains(form), "{name}: {form} is in the project");
        }

        let run = &user.app.state.model.simulation.retained.runs[0];
        let again = &app.state.model.simulation.retained.runs[0];
        assert_eq!(again.analyses.len(), run.analyses.len(), "{name}");
        let mut searched = 0;
        for (whole, kept) in run.analyses.iter().zip(&again.analyses) {
            let has = |column: &str| kept.waveforms.iter().any(|kept| kept.name == column);
            let texts = |samples: &SharedWaveformValues| {
                let samples = samples.read_whole().expect("kept").to_vec();
                samples
                    .into_iter()
                    .map(|sample| serde_json::to_string(&sample).expect("a number"))
                    .collect::<Vec<_>>()
            };
            // The axis of the kept ones is there, too.
            let mut kept_samples = HashSet::new();
            let mut hidden_samples = HashSet::new();
            for column in &whole.waveforms {
                kept_samples.extend(texts(&column.x));
                match has(&column.name) {
                    true => kept_samples.extend(texts(&column.y)),
                    false => hidden_samples.extend(texts(&column.y)),
                }
            }
            if name == "hidden-logic" {
                let [time] = kept.waveforms.as_slice() else {
                    panic!("only the times of the run are kept");
                };
                assert_eq!(time.x.read_whole(), time.y.read_whole());
            }
            for column in &whole.waveforms {
                let is_kept = shown.iter().any(|node| is_of(&column.name, node))
                    || formula.is_some() && is_of(&column.name, "base");
                assert_eq!(has(&column.name), is_kept, "{name}: {}", column.name);
            }
            // A round number can be anything.
            let hidden = hidden_samples.difference(&kept_samples);
            for sample in hidden.filter(|text| text.len() > 12) {
                assert!(!project.contains(sample), "{name}: {sample} is there");
                searched += 1;
            }
        }
        assert!(
            searched > 10 || name == "hidden-logic",
            "{name}: {searched}"
        );
        if name == "hidden-logic" {
            let Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) =
                &again.analyses[0].result_payload
            else {
                panic!("the project keeps the net that is shown");
            };
            let mut nets = digital_traces.iter().map(|trace| &trace.node_name);
            assert!(nets.all(|net| is_of(net, "q")), "{digital_traces:?}");
        }
        assert_same_results(&built, app, name);
    }
}

/// The gain on the page is the one that 1 k and 1 n have.
fn check_low_pass(built: &Built) {
    let results = &built.packed.page.results;
    let words: Vec<&str> = results.iter().map(|result| result.about.as_str()).collect();
    assert!(words.contains(&"1 kHz to 10 MHz, 81 points"), "{words:?}");
    let gain = results
        .iter()
        .flat_map(|result| &result.figures)
        .filter_map(|figure| match &figure.content {
            Content::Strips(strips) => Some(strips),
            _ => None,
        })
        .find_map(|strips| {
            let mut decibels = strips.strips.iter().filter(|strip| strip.y.unit == "dB");
            let trace = decibels.find_map(|strip| {
                let mut traces = strip.traces.iter();
                traces.find(|trace| trace.name.to_lowercase().contains("out"))
            })?;
            Some((strips, trace.runs.first()?))
        });
    let (strips, run) = gain.expect("the gain is drawn");
    let data = &strips.data[run.data as usize];
    let frequencies = x_of(&built.packed, data);
    let decibels = column(&built.packed, data, run.y);
    assert_eq!(frequencies.len(), 81);
    for (frequency, decibels) in frequencies.iter().zip(&decibels) {
        let turn = 2.0 * std::f64::consts::PI * frequency * 1e-6;
        let expected = -10.0 * (1.0 + turn * turn).log10();
        assert!(
            (decibels - expected).abs() < 1e-6,
            "{frequency} Hz: {decibels} dB, not {expected}"
        );
    }
}

/// The lanes of a mixed run hold every change of their nets, at the times
/// the run has them.
#[test]
fn a_digital_run_keeps_every_change() {
    let mut app = deck_project(
        "* logic net\nV1 a 0 PULSE(0 5 0 1n 1n 4n 10n)\nabr [a] [en] adc\n\
         .model adc adc_bridge(in_low=1 in_high=2)\nainv en q inv\n\
         .model inv d_inverter\n.tran 0.1n 20n\n.end\n",
        "digital.cir",
    );
    let run = &app.state.model.simulation.retained.runs[0];
    let analysis = &run.analyses[0];
    let Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) =
        &analysis.result_payload
    else {
        panic!("the run keeps its changes");
    };
    // The author puts every digital net on the plot.
    let plotted = AnalysisPresentationKey::new(run.dataset_id, analysis);
    for trace in digital_traces {
        let column = format!("D({})", trace.node_name);
        app.state.results.results.session.waveform_visibility.set(
            SourceWaveformPresentationKey::new(plotted, column),
            Some(true),
        );
    }
    let built = publish(contents(&app.state), |_| {});
    assert_eq!(built.left_out, []);
    let strips = strips(&built, 0);
    let lanes: Vec<_> = strips
        .strips
        .iter()
        .flat_map(|strip| &strip.lanes)
        .collect();
    assert_eq!(lanes.len(), digital_traces.len(), "{strips:?}");
    for trace in digital_traces {
        let lane = lanes
            .iter()
            .find(|lane| lane.name.contains(&trace.node_name))
            .unwrap_or_else(|| panic!("{} is not in {strips:?}", trace.node_name));
        let changes = built.packed.file(lane.events).expect("its changes");
        let changes: Events = serde_json::from_slice(&changes).expect("changes");
        let times: Vec<f64> = trace.points.iter().map(|point| point.time_s).collect();
        assert!(times.len() > 3, "{} has {times:?}", trace.node_name);
        assert_eq!(bits(&changes.at), bits(&times));
        assert!(changes.to.windows(2).all(|pair| pair[0] != pair[1]));
    }
    keep(&built, "digital");
}

/// A capture that was read from a file is a result like any other, with the
/// half level that RSpice reads an unknown value as.
#[test]
fn a_capture_from_a_file_is_a_result() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    apply_imported_result_dataset(
        &mut app.state.results_parts(),
        "capture.vcd",
        b"$timescale 1ns $end\n$scope module top $end\n$var wire 1 ! clk $end\n\
          $var wire 4 # count $end\n$upscope $end\n$enddefinitions $end\n\
          #0\n0!\nbxxxx #\n#1\n1!\nb0001 #\n#2\n0!\nbzz10 #\n#4\n1!\n",
    )
    .expect("the capture is read");
    // An imported file plots nothing until its reader ticks a signal.
    let runs = &mut app.state.model.simulation.retained.runs;
    *runs = vec![plot_every_signal(runs[0].clone())].into();
    let built = publish(contents(&app.state), |_| {});
    assert_eq!(built.left_out, []);
    let strips = strips(&built, 0);
    let data = &strips.data[0];
    let of = |name: &str| {
        let traces = strips.strips.iter().flat_map(|strip| &strip.traces);
        let mut traces = traces.filter(|trace| trace.name == name);
        column(
            &built.packed,
            data,
            traces.next().expect("a curve").runs[0].y,
        )
    };
    assert_eq!(of("top.clk"), [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(of("top.count"), [0.5, 1.0, 0.5, 0.5]);
}

/// A deck project carries its deck and what the deck reads, each named
/// without its folder, and opens again from what the page holds.
#[test]
fn a_deck_goes_with_the_files_it_reads() {
    let place = folder("deck");
    let models = place.join("vendor kit");
    std::fs::create_dir_all(&models).expect("a folder");
    std::fs::write(
        models.join("diode.lib"),
        "* diode\n.model dfast D(IS=1e-14)\n",
    )
    .expect("ok");
    std::fs::write(place.join("load.inc"), "RL out 0 1k\n").expect("ok");
    let include = models.join("diode.lib").display().to_string();
    let deck = format!(
        "* rectifier\nV1 in 0 SIN(0 5 1k)\nD1 in out dfast\n.include \"{include}\"\n\
         .include load.inc\n.tran 10u 2m\n.end\n"
    );
    let path = place.join("rectifier.cir");
    let mut app = RSpiceApp::test_instance();
    assert!(
        app.state
            .open_test_deck(deck.clone(), Some(path), "rectifier.cir")
    );
    let contents_now = contents(&app.state);
    let choices = contents_now.choices();
    let outline = contents_now.outline(&choices);
    let names: Vec<&str> = outline
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "Notes",
            "rectifier.cir",
            "load.inc",
            "diode.lib",
            "Project file, to open in RSpice"
        ]
    );
    let diode = entry(&outline, "diode.lib");
    assert!(!choices.ticked.contains(&diode.id), "someone else's model");
    assert!(choices.ticked.contains(&entry(&outline, "load.inc").id));

    // Without the model: the page says that the circuit needs it, and
    // neither the page nor its project holds a word of it.
    let built = publish(contents_now, |_| {});
    let page = &built.packed.page;
    let needed = page.texts.iter().find(|text| text.name == "diode.lib");
    assert_eq!(needed.expect("it is named").file, None);
    let shown = text(&built.packed, "rectifier.cir").expect("the deck");
    assert!(shown.contains(".include \"diode.lib\""), "{shown}");
    let (_, project) = reopened(&built, "deck-without");
    assert!(
        !project.contains("IS=1e-14"),
        "the model is not in the project"
    );
    assert_names_no_folder(&project);

    // With it: the project opens and has the deck and both files.
    let id = diode.id.clone();
    let built = publish(contents(&app.state), |choices| {
        choices.ticked.insert(id);
    });
    assert!(
        text(&built.packed, "diode.lib")
            .expect("the model")
            .contains("IS=1e-14")
    );
    let (again, project) = reopened(&built, "deck-with");
    assert!(project.contains("IS=1e-14"));
    assert_names_no_folder(&project);
    let [held] = again.state.model.workspace.content.decks.as_slice() else {
        panic!("one deck");
    };
    let rspice_design::deck::DeckSource::Stored(held) = &held.source else {
        panic!("the deck is in the project");
    };
    assert_eq!(held.files.len(), 2);
    let _ = std::fs::remove_dir_all(place);
}

/// A model its maker encrypted cannot be ticked, one the author leaves out is
/// named and nothing more, and what goes on the page is what the project file
/// holds.
#[test]
fn a_model_that_is_left_out_is_nowhere_on_the_page() {
    let place = folder("models");
    let open = place.join("SECRETAMP.lib");
    std::fs::write(
        &open,
        "* made by someone\n.subckt SECRETAMP inp inn out\nEhidden out 0 inp inn 173846.205517\n.ends\n",
    )
    .expect("written");
    let sealed = place.join("SEALED.lib");
    std::fs::write(
        &sealed,
        ".subckt PLAIN a b\nR1 a b 1k\n.ends\n\
         .subckt SEALED a b\n.prot\nsm94K2qq1\n.unprot\n.ends\n",
    )
    .expect("written");
    let mut user = solved(EXAMPLES[0]);
    for file in [&open, &sealed] {
        user.app
            .state
            .model
            .model_library_manager
            .load_library_file(file, None)
            .expect("the model file is read");
    }
    run(&mut user);
    let contents = contents(&user.app.state);
    let choices = contents.choices();
    let outline = contents.outline(&choices);
    let left = entry(&outline, "SECRETAMP.lib");
    assert_eq!(left.about, "Model, not written by you");
    assert_eq!(left.state, EntryState::Ready);
    assert!(!choices.ticked.contains(&left.id));
    let refused = entry(&outline, "SEALED.lib");
    assert_eq!(
        refused.state,
        EntryState::LeftOut("Encrypted by its maker".to_owned())
    );

    // Ticking it all the same changes nothing.
    let id = refused.id.clone();
    let built = publish(contents, |choices| {
        choices.ticked.insert(id);
    });
    let netlist = text(&built.packed, "Netlist").expect("the netlist is on the page");
    for named in [".include \"SECRETAMP.lib\"", ".include \"SEALED.lib\""] {
        assert!(netlist.contains(named), "{netlist}");
    }
    assert_names_no_folder(&netlist);
    let (_, project) = reopened(&built, "models");
    assert_names_no_folder(&project);
    for hidden in ["Ehidden", "173846.205517", "sm94K2qq1", "made by someone"] {
        assert!(!project.contains(hidden), "{hidden} is in the project");
        for index in 0..built.packed.page.store.len() as u32 {
            let bytes = built.packed.file(index).expect("a file");
            let held = String::from_utf8_lossy(&bytes);
            assert!(
                !held.contains(hidden),
                "{hidden} is in file {index}: {held}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(place);
}

/// The project on the page holds the ticked results and nothing of the
/// others, and says which page it came from.
#[test]
fn the_project_on_the_page_holds_only_what_is_ticked() {
    let user = solved(EXAMPLES[1]);
    let contents = contents(&user.app.state);
    let all = contents.outline(&contents.choices());
    let results: Vec<_> = all
        .entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Result)
        .collect();
    let [point, sweep] = results.as_slice() else {
        panic!("an operating point and a sweep: {results:?}");
    };
    let (point, sweep) = (point.id.clone(), sweep.id.clone());
    let mut choices = contents.choices();
    choices.author = "R. Reader".to_owned();
    choices.ticked.remove(&sweep);
    let progress = Progress::default();
    let built =
        now(contents.build(&choices, Some("23456789abcd"), &progress)).expect("the page is made");
    check::check(&built.packed.page).expect("the server takes the page");
    assert_eq!(built.packed.page.results.len(), 1);
    assert!(built.bytes.contains_key(&point) && !built.bytes.contains_key(&sweep));

    let (mut app, _) = reopened(&built, "ticked");
    let runs = &app.state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 1);
    let [kept] = runs[0].analyses.as_slice() else {
        panic!("one result is kept");
    };
    assert!(
        kept.dc_op.is_some(),
        "the operating point is the ticked one"
    );
    let based_on = &app.state.model.workspace.content.publication.based_on;
    let from = based_on
        .as_ref()
        .expect("the copy says what it is based on");
    assert_eq!(
        (
            from.title.as_str(),
            from.author.as_str(),
            from.slug.as_str()
        ),
        ("Voltage Divider", "R. Reader", "23456789abcd")
    );
    // Published in its turn, it is a new page that names the first one.
    let contents = self::contents(&app.state);
    let again = publish(contents, |choices| choices.title = "A copy".to_owned());
    let named = again.packed.page.based_on.as_ref().expect("based on");
    assert_eq!(named.slug, "23456789abcd");
    app.state
        .model
        .workspace
        .content
        .set_publication(Default::default());
    let alone = publish(self::contents(&app.state), |_| {});
    assert_eq!(alone.packed.page.based_on, None);
}

/// The project of somebody's page opens as a new one that knows its page.
/// Whatever its author wrote in it of a computer is gone, so that opening it
/// reads no file and saving it writes none of theirs.
#[test]
fn the_project_of_a_page_opens_as_a_new_one_and_names_no_file() {
    use rspice_app_cloud::services::shared_page::{SharedProject, open};
    use rspice_app_services::io::{ProjectSnapshot, project_io::load_project_text};
    use rspice_app_state::workbench::app_state::model::LibraryReference;
    use rspice_design::library::folder::LibraryPath;
    use rspice_formats::project_results::TextWithSamples;

    let written = |project: &ProjectSnapshot| {
        let savable = project.file.savable().expect("the project can be saved");
        let text = TextWithSamples::of(|text| savable.write_to(text));
        let text = text.expect("the project is written");
        let pieces = text
            .pieces()
            .map(|piece| piece.text().expect("its samples are read"));
        String::from_utf8(pieces.flat_map(|text| text.into_owned()).collect())
            .expect("a project is text")
    };
    let user = solved(EXAMPLES[1]);
    let built = publish(contents(&user.app.state), |_| {});
    let index = built.packed.page.project.expect("the page has a project");
    let bytes = built.packed.file(index).expect("the project unpacks");
    let text = String::from_utf8(bytes).expect("a project is text");
    let mut project = load_project_text(&text, None).expect("the project opens");
    let file = &mut project.file;
    file.workspace.publication.slug = Some("bcdefghjkmnp".to_owned());
    file.workspace.last_hardcopy_setups.keep(
        rspice_hardcopy_contract::HardcopyDocumentId::new(),
        &rspice_hardcopy_contract::HardcopySetup::default(),
    );
    file.workspace.project.path = Some(PathBuf::from("//elsewhere.test/theirs.rspiceproj"));
    file.libraries.insert_reference(LibraryReference::new(
        "theirs",
        LibraryPath::new("//elsewhere.test/share").expect("a path"),
        uuid::Uuid::new_v4(),
    ));
    let text = written(&project);
    assert!(text.contains("elsewhere.test"));

    let from = built.packed.page.clone();
    let project = open(
        text.into_bytes(),
        BasedOn {
            title: from.title,
            author: from.author,
            slug: "23456789abcd".to_owned(),
        },
    )
    .expect("the project of the page opens");
    let mut app = RSpiceApp::test_instance();
    app.cloud.publishing.web.hold(SharedProject {
        project,
        url: "https://share.rspice.app/23456789abcd/v1".to_owned(),
    });
    app.open_shared_project();
    let content = &app.state.model.workspace.content;
    assert_eq!(
        content.project.name(),
        user.app.state.model.workspace.content.project.name()
    );
    assert_eq!(content.project.path, None);
    assert_eq!(content.publication.slug, None);
    assert_eq!(content.last_hardcopy_setups, Default::default());
    let based_on = content.publication.based_on.as_ref().expect("its page");
    assert_eq!(based_on.slug, "23456789abcd");
    assert_eq!(app.state.model.simulation.retained.runs.len(), 1);
    assert!(app.state.closing_loses_nothing(), "its page still has it");
    let held = rspice_app_services::workbench::lifecycle::project_lifecycle::snapshot(&app.state)
        .expect("the project is read");
    assert!(!written(&held).contains("elsewhere.test"));
}

/// Choices saved in the project start the next version, which can tell a new
/// result from one that is gone.
#[test]
fn the_next_version_starts_from_the_last_one() {
    let mut user = solved(EXAMPLES[1]);
    let contents = contents(&user.app.state);
    let choices = contents.choices();
    let entries = contents.outline(&choices).as_published(&choices);
    let mut held = user.app.state.model.workspace.content.publication.clone();
    held.choices = Some(choices.clone());
    held.version = Some(rspice_project::publication::PublishedVersion { number: 3, entries });
    user.app.state.model.workspace.content.set_publication(held);

    // The same results after another run are the same entries.
    run(&mut user);
    let next = self::contents(&user.app.state);
    assert_eq!(next.choices(), choices);
    let outline = next.outline(&choices);
    assert_eq!(outline.version, Some(3));
    assert_eq!(outline.gone, Vec::<String>::new());
    let new: Vec<_> = outline
        .entries
        .iter()
        .filter(|entry| entry.is_new)
        .collect();
    assert!(new.is_empty(), "{new:?}");

    user.app.state.model.simulation.retained.runs = Vec::new().into();
    let outline = self::contents(&user.app.state).outline(&choices);
    assert_eq!(outline.gone.len(), 2, "both results are gone: {outline:?}");
}

/// Stopping ends the work with no page.
#[test]
fn stopping_makes_no_page() {
    let user = solved(EXAMPLES[1]);
    let contents = contents(&user.app.state);
    let mut choices = contents.choices();
    choices.author = "R. Reader".to_owned();
    let progress = Progress::default();
    progress.cancel();
    assert!(matches!(
        now(contents.build(&choices, None, &progress)),
        Err(rspice_app_publish::BuildError::Cancelled)
    ));
}
