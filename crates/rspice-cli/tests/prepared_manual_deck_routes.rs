//! A mixed deck the CLI runs runs on the application's prepared manual-deck
//! route with the CLI's numbers.
//!
//! The CLI compiles a deck's Verilog files as one unit, reads a source's
//! local `include headers beside it, and reads a source line written in an
//! included netlist file relative to that file. The Netlist & Script page
//! prepares the same deck through
//! `rspice_simulation::execution::preparation::build_prepared_manual_deck`,
//! which seals those sources by content first. Each deck here runs through
//! `rspice run` and through that route; the time axis and every node
//! voltage and branch current are bit-identical, and every digital event
//! falls at the same time with the same value.
//!
//! A deck's `.PSP` or `.HBSP` card gives the CLI's periodic S-parameter
//! document the numbers the prepared route publishes, its noise traces and
//! noise parameters included, and a Spectre `psp` or `hbsp` runs through the
//! CLI to the numbers of the SPICE card it states.

mod common;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;

use common::{passed, run_to_json, test_dir};
use rspice_core::abort_signal::NoAbort;
use rspice_core::execution::result_document::{AnalysisResultDocument, AxisValues, SeriesValues};
use rspice_core::netlist::IncludeProcessor;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_simulation::analysis_preparation::AnalysisInputs;
use rspice_simulation::error::SimulationError;
use rspice_simulation::execution::preparation::{
    ManualSourceInputs, RunPreparationInputs, build_prepared_manual_deck,
};
use rspice_simulation::execution::{
    HeadlessRunInput, HeadlessSourceResolver, HeadlessTaskRequest, PreparedRunAuthorization,
    prepare_headless_run,
};
use rspice_simulation::manual_deck::build_manual_deck_queue_with_runtimes;
use rspice_simulation::netlist_gen::{NetlistSourceData, NetlistSourceHost, TableRoute};
use rspice_simulation::netlist_preparation::{IncludeSearchChain, seal_deck_hdl_sources};
use rspice_simulation::preparation::QueuedAnalysis;
use rspice_simulation::results::SimulationResult;
use rspice_vocabulary::product::AnalysisInstanceId;

/// A manual deck reads no schematic source tables; asking for one is a bug.
struct NoSchematicFiles;

impl NetlistSourceHost for NoSchematicFiles {
    fn route_retaining(
        &self,
        _: &str,
        _: Option<&Path>,
        _: Option<&rspice_design::stimulus_library::definition::StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        panic!("a manual deck asked for a schematic source table")
    }
    fn is_file(&self, _: &str) -> std::io::Result<bool> {
        panic!("a manual deck asked for schematic file metadata")
    }
    fn engine_refusal(&self, _: &str, _: Option<u16>) -> Option<String> {
        panic!("a manual deck asked for a schematic source file")
    }
    fn named_file_matches(
        &self,
        _: &str,
        _: &rspice_design::stimulus_library::definition::StoredDataFile,
    ) -> Option<bool> {
        panic!("a manual deck asked for a retained-file comparison")
    }
    fn subcircuits_in(&self, _: &str) -> std::collections::BTreeSet<String> {
        panic!("a manual deck asked for the subcircuits of a schematic's file")
    }
    fn reads_named_files(&self) -> bool {
        true
    }
}

/// The deck at `origin` prepared as the Netlist & Script page prepares a
/// saved deck, with no project around it, and run task by task.
fn prepared_manual_run(origin: &Path) -> Vec<SimulationResult> {
    run_tasks(prepared_manual_tasks(origin))
}

/// The tasks of the deck at `origin` prepared as the Netlist & Script page
/// prepares a saved deck.
fn prepared_manual_tasks(
    origin: &Path,
) -> VecDeque<rspice_simulation::execution::AuthorizedTaskDispatch> {
    let snapshot = prepared_manual_snapshot(origin)
        .unwrap_or_else(|error| panic!("{} prepares: {error}", origin.display()));
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .expect("the snapshot is authorized");
    dispatch.into_tasks()
}

/// The deck at `origin` prepared as the Netlist & Script page prepares a
/// saved deck, with no project around it.
fn prepared_manual_snapshot(
    origin: &Path,
) -> Result<
    rspice_simulation::execution::PreparedRunSnapshot,
    rspice_simulation::execution::PreparationError,
> {
    let source = std::fs::read_to_string(origin).expect("read the deck");
    let inputs: RunPreparationInputs<'_, (), ()> = RunPreparationInputs {
        analysis: AnalysisInputs {
            sim_setup: &Default::default(),
            schematic: &Default::default(),
            testbench: &Default::default(),
            selected_components: &Default::default(),
            selection_occurrence: None,
            runs: &[],
            active_run: None,
            project_revision: Default::default(),
            plan_payloads: &[],
        },
        project: &Default::default(),
        models: &Default::default(),
        libraries: &Default::default(),
        project_sources: &Default::default(),
        design_management: &Default::default(),
        configuration_sets: &Default::default(),
        source_data: NetlistSourceData::project(&NoSchematicFiles, None, StimulusLibrary::empty()),
        schematic_file: None,
        schematic_topology_revision: 0,
        imported_transient_checkpoints: &Default::default(),
        max_parallel_workers: None,
        machine_memory: None,
        library_folders: &[],
        compilation: None,
        design_checks: Default::default(),
        retention: rspice_simulation::execution::preparation::RunRetention::DEFAULT,
    };
    build_prepared_manual_deck(
        &inputs,
        ManualSourceInputs {
            source: &source,
            origin: Some(origin),
            stored: None,
        },
    )
}

/// The deck at `origin` prepared on the headless route the conformance
/// runner and `rspice study` run: its HDL sealed, each line an included file
/// writes sealed where it stands, its one `.tran` card the task and the rest
/// the circuit.
fn headless_run(origin: &Path) -> Vec<SimulationResult> {
    run_tasks(headless_tasks(origin))
}

/// The tasks of the deck at `origin` prepared on the headless route.
fn headless_tasks(origin: &Path) -> VecDeque<rspice_simulation::execution::AuthorizedTaskDispatch> {
    let source = std::fs::read_to_string(origin).expect("read the deck");
    let (cards, circuit): (Vec<&str>, Vec<&str>) = source
        .lines()
        .partition(|line| line.trim_start().to_ascii_lowercase().starts_with(".tran"));
    let [card] = cards.as_slice() else {
        panic!("one .tran card, saw {cards:?}");
    };
    let circuit = circuit.join("\n") + "\n";
    let sealed = seal_deck_hdl_sources(
        &circuit,
        Some(origin),
        &IncludeSearchChain::default(),
        rspice_core::ResourceLimits::default(),
    )
    .unwrap_or_else(|refusal| panic!("the deck's sources seal: {refusal:?}"));
    let expanded = IncludeProcessor::new(origin.parent().expect("a deck directory"))
        .expand_content_rewriting(&sealed.source, origin, &mut |location, _| {
            sealed.included_line(location)
        })
        .expect("the deck's includes expand");
    let body: Vec<&str> = expanded
        .lines()
        .filter(|line| !line.trim().eq_ignore_ascii_case(".end"))
        .collect();
    let queue = build_manual_deck_queue_with_runtimes(
        &format!("{}\n{card}\n.end\n", body.join("\n")),
        &sealed.runtimes,
        rspice_core::ResourceLimits::default(),
    )
    .unwrap_or_else(|error| panic!("the card lowers: {error:?}"));
    let tasks = queue
        .into_iter()
        .map(|queued| HeadlessTaskRequest {
            instance_id: AnalysisInstanceId::new(),
            label: "Transient".to_owned(),
            dependencies: Vec::new(),
            analysis: QueuedAnalysis {
                spec: queued.spec,
                config: None,
                spec_options: queued.spec_options,
                analysis_line: (*card).to_owned(),
                numeric_override: None,
            },
        })
        .collect();
    let mut input = HeadlessRunInput::new(&sealed.source, origin, tasks);
    input.resolver = HeadlessSourceResolver::Native {
        include_search_paths: Vec::new(),
    };
    input.veriloga_runtimes = sealed.runtimes;
    input.included_hdl_lines = sealed.included;
    let snapshot = prepare_headless_run(input, &NoAbort)
        .unwrap_or_else(|error| panic!("{} prepares headless: {error}", origin.display()));
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .expect("the snapshot is authorized");
    dispatch.into_tasks()
}

/// Run dispatched tasks one by one, threading each producer's artifact.
fn run_tasks(
    pending: VecDeque<rspice_simulation::execution::AuthorizedTaskDispatch>,
) -> Vec<SimulationResult> {
    try_run_tasks(pending).unwrap_or_else(|error| panic!("the task solves: {error}"))
}

/// [`run_tasks`], to the first task's error.
fn try_run_tasks(
    mut pending: VecDeque<rspice_simulation::execution::AuthorizedTaskDispatch>,
) -> Result<Vec<SimulationResult>, Box<SimulationError>> {
    let mut artifacts = HashMap::new();
    let mut runner = rspice_simulation::runner::SimulationRunner::new();
    let mut results = Vec::new();
    while let Some(task) = pending.pop_front() {
        let instance = task.instance_id();
        let resolved = task
            .resolve_dependency_artifacts(&artifacts)
            .expect("dependency artifacts resolve");
        let producer = resolved.artifact_producer().expect("an artifact producer");
        runner
            .start_prepared(resolved, false)
            .unwrap_or_else(|error| panic!("the task starts: {error}"));
        let outcome = loop {
            if let Some(outcome) = runner.poll_result() {
                break outcome;
            }
            runner.drain_engine_log();
            std::thread::sleep(Duration::from_millis(5));
        };
        let simulated = outcome.map_err(Box::new)?;
        if let Some(artifact) = producer
            .capture(&simulated, &pending)
            .expect("the artifact is captured")
        {
            artifacts.insert(instance, artifact);
        }
        results.push(simulated);
    }
    Ok(results)
}

/// `rspice run <deck>` to a JSON result document: the deck's one analysis, or
/// the transient its script runs.
fn cli_run(origin: &Path) -> serde_json::Value {
    let output = origin.with_extension("json");
    passed(&run_to_json(origin, &output));
    let text = std::fs::read_to_string(&output)
        .or_else(|_| std::fs::read_to_string(origin.with_extension("tran-001.json")))
        .expect("read the CLI result");
    serde_json::from_str(&text).expect("the CLI result is JSON")
}

fn reals(values: &serde_json::Value) -> Vec<f64> {
    values
        .as_array()
        .unwrap_or_else(|| panic!("an array of reals: {values}"))
        .iter()
        .map(|value| value.as_f64().expect("a real"))
        .collect()
}

fn same_bits(what: &str, cli: &[f64], prepared: &[f64]) {
    assert_eq!(cli.len(), prepared.len(), "{what}: sample count");
    for (index, (want, got)) in cli.iter().zip(prepared).enumerate() {
        assert_eq!(
            want.to_bits(),
            got.to_bits(),
            "{what}[{index}]: CLI {want:e}, prepared route {got:e}"
        );
    }
}

/// The XSPICE event code of a CLI digital point's state and strength: the
/// code the prepared route records for the same value.
fn event_code(point: &serde_json::Value) -> u8 {
    use rspice_core::execution::result_document::{DigitalStateTag, DigitalStrengthTag};
    let state: DigitalStateTag =
        serde_json::from_value(point["state"].clone()).expect("a state tag");
    let strength: DigitalStrengthTag =
        serde_json::from_value(point["strength"].clone()).expect("a strength tag");
    rspice_core::xspice::DigitalValue {
        state: state.into(),
        strength: strength.into(),
    }
    .event_code()
}

/// The CLI's transient and the prepared route's agree: the same time axis,
/// every voltage and current bit for bit, and every digital event at the
/// same time with the same value. Returns the digital events of `node`.
fn assert_same_transient(deck: &Path, node: &str) -> Vec<(f64, String)> {
    assert_same_transient_on(deck, node, prepared_manual_run)
}

/// The CLI's transient of `deck` against `route`'s, bit for bit; the events
/// of digital `node`, as the CLI states them.
fn assert_same_transient_on(
    deck: &Path,
    node: &str,
    route: fn(&Path) -> Vec<SimulationResult>,
) -> Vec<(f64, String)> {
    let cli = cli_run(deck);
    let prepared = route(deck);
    let [
        SimulationResult::Transient {
            time,
            waveforms,
            events,
            ..
        },
    ] = prepared.as_slice()
    else {
        panic!("one transient, saw {} results", prepared.len());
    };
    same_bits(
        "time",
        &reals(&cli["axes"][0]["values"]["values"]),
        &time.read_whole().expect("engine samples"),
    );
    let signals = cli["signals"].as_array().expect("the CLI's signals");
    assert!(!signals.is_empty());
    for signal in signals {
        let name = signal["descriptor"]["canonicalName"]
            .as_str()
            .expect("a signal name");
        // The prepared route names a node voltage by its node alone.
        let key = name
            .strip_prefix("v(")
            .and_then(|node| node.strip_suffix(')'))
            .unwrap_or(name);
        let waveform = waveforms
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
            .map(|(_, waveform)| waveform)
            .unwrap_or_else(|| {
                panic!(
                    "the prepared route has no {name}: {:?}",
                    waveforms.keys().collect::<Vec<_>>()
                )
            });
        same_bits(
            name,
            &reals(&signal["values"]["samples"]),
            &waveform.y_values.read_whole().expect("engine samples"),
        );
    }
    let traces = cli["payload"]["digitalTraces"]
        .as_array()
        .expect("the CLI's digital traces");
    assert_eq!(traces.len(), events.digital.len(), "digital traces");
    let mut seen = Vec::new();
    for trace in traces {
        let name = trace["nodeName"].as_str().expect("a node name");
        let history = events
            .digital
            .iter()
            .find(|history| history.node_name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("the prepared route has no digital {name}"));
        let points = trace["points"].as_array().expect("points");
        let cli_events: Vec<(u64, u8)> = points
            .iter()
            .map(|point| {
                let time = point["time"].as_f64().expect("a time");
                (time.to_bits(), event_code(point))
            })
            .collect();
        let prepared_events: Vec<(u64, u8)> = history
            .points
            .iter()
            .map(|point| (point.time_s.to_bits(), point.value_code))
            .collect();
        assert_eq!(cli_events, prepared_events, "digital {name}");
        if name.eq_ignore_ascii_case(node) {
            seen = points
                .iter()
                .map(|point| {
                    let time = point["time"].as_f64().expect("a time");
                    (time, point["state"].as_str().expect("a state").to_owned())
                })
                .collect();
        }
    }
    seen
}

const LEAF: &str = "`timescale 1ns/1ps\nmodule leaf(y);\n  output y;\n  reg y;\n  \
                    initial y = 1'b0;\n  always #5 y = ~y;\nendmodule\n";
const TOP: &str = "`timescale 1ns/1ps\nmodule top(q);\n  output q;\n  wire q;\n  \
                   leaf u1(.y(q));\nendmodule\n";
const CIRCUIT: &str = "X1 q top\nR1 q 0 1k\n.tran 0.1n 20n\n.end\n";

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, text).expect("write the file");
}

/// The clock toggles every 5 ns from 0 at time zero.
fn assert_clock(events: &[(f64, String)]) {
    let expected = [
        (0.0, "zero"),
        (5e-9, "one"),
        (10e-9, "zero"),
        (15e-9, "one"),
        (20e-9, "zero"),
    ];
    assert_eq!(events.len(), expected.len(), "{events:?}");
    for ((time, state), (want_time, want_state)) in events.iter().zip(expected) {
        assert!((time - want_time).abs() < 1e-18, "{events:?}");
        assert_eq!(state, want_state, "{events:?}");
    }
}

/// `top` in one file instantiates `leaf` from another: one compilation
/// unit on both routes.
/// A Verilog-A module that writes one line, in each analysis it takes part
/// in, to `log.txt`, opened `"w"`.
const EVERY_ANALYSIS: &str = "`include \"disciplines.vams\"\nmodule log(x); inout x; electrical x;\n\
     integer fd;\nanalog begin\n@(initial_step) begin fd = $fopen(\"log.txt\", \"w\");\n\
     $fdisplay(fd, \"analysis\"); end\nI(x) <+ V(x) / 1k;\nend\nendmodule\n";

/// LRM 2.4 section 9.5.1.1: a file one analysis of a run opened in a write
/// mode, a later analysis that opens it in that mode appends to. `rspice
/// run` solves a deck's `.op` and `.tran` on one engine; the prepared route
/// runs each card as its own task. Both write the relative `log.txt` beside
/// the deck, and leave the same bytes there: both lines.
#[test]
fn a_decks_analyses_write_one_file_the_same_on_the_cli_and_the_prepared_route() {
    let dir = test_dir("prepared_route_hdl_run_files");
    write(dir.path(), "log.va", EVERY_ANALYSIS);
    write(
        dir.path(),
        "deck.cir",
        "* a deck's analyses write one file\n.hdl \"log.va\"\n\
         v1 s 0 1\nxa s log\n.op\n.tran 1n 10n\n.end\n",
    );
    let deck = dir.path().join("deck.cir");
    let log = dir.path().join("log.txt");
    let run = run_to_json(&deck, &dir.path().join("deck.json"));
    passed(&run);
    let cli = std::fs::read(&log).unwrap_or_else(|error| {
        let beside: Vec<_> = std::fs::read_dir(dir.path())
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default();
        panic!(
            "the CLI's run wrote no log.txt beside the deck ({error}); the deck's folder \
             holds {beside:?}; log.txt in the working directory: {}; stderr: {}",
            Path::new("log.txt").exists(),
            String::from_utf8_lossy(&run.stderr)
        )
    });
    std::fs::remove_file(&log).expect("clear the CLI's file");
    assert_eq!(prepared_manual_run(&deck).len(), 2);
    let prepared = std::fs::read(&log).expect("the prepared run wrote log.txt");
    assert_eq!(
        String::from_utf8_lossy(&prepared),
        String::from_utf8_lossy(&cli)
    );
    assert_eq!(cli, b"analysis\nanalysis\n");
}

#[test]
fn a_module_of_one_file_instantiating_one_of_another_gives_the_clis_numbers() {
    let dir = test_dir("prepared-unit");
    write(&dir, "rtl/top.v", TOP);
    write(&dir, "lib/leaf.v", LEAF);
    write(
        &dir,
        "deck.cir",
        &format!("two-file unit\n.hdl \"rtl/top.v\"\n.hdl \"lib/leaf.v\"\n{CIRCUIT}"),
    );
    assert_clock(&assert_same_transient(&dir.join("deck.cir"), "q"));
}

/// `leaf.v` reads its half period from a header beside it, which the
/// prepared route seals with it.
#[test]
fn a_local_include_header_gives_the_clis_numbers() {
    let dir = test_dir("prepared-header");
    write(&dir, "models/half.vh", "`define HALF 5\n");
    write(
        &dir,
        "models/leaf.v",
        &format!(
            "`include \"half.vh\"\n{}",
            LEAF.replace("#5", "#`HALF").replace("leaf", "clk")
        ),
    );
    write(
        &dir,
        "deck.cir",
        "header\n.hdl \"models/leaf.v\"\nX1 q clk\nR1 q 0 1k\n.tran 0.1n 20n\n.end\n",
    );
    assert_clock(&assert_same_transient(&dir.join("deck.cir"), "q"));
}

/// The sources are named in an included file, relative to it.
#[test]
fn source_lines_of_an_included_file_give_the_clis_numbers() {
    let dir = test_dir("prepared-included");
    write(&dir, "rtl/top.v", TOP);
    write(&dir, "lib/leaf.v", LEAF);
    write(
        &dir,
        "models/clock.inc",
        "* the clock's sources, named relative to this file\n.hdl \"../rtl/top.v\"\n\
         .hdl \"../lib/leaf.v\"\n",
    );
    write(
        &dir,
        "deck.cir",
        &format!("included sources\n.include \"models/clock.inc\"\n{CIRCUIT}"),
    );
    assert_clock(&assert_same_transient(&dir.join("deck.cir"), "q"));
    // The headless route seals the included file's lines where they stand,
    // as the prepared manual-deck route does.
    assert_clock(&assert_same_transient_on(
        &dir.join("deck.cir"),
        "q",
        headless_run,
    ));
}

/// A source line in a false `.if` branch is skipped as every other line
/// there is, in the deck and in a file it includes, on every route: its file
/// does not exist and nothing reads it.
#[test]
fn a_source_line_in_a_false_branch_is_skipped_on_every_route() {
    let dir = test_dir("prepared-false-branch");
    write(&dir, "rtl/top.v", TOP);
    write(&dir, "lib/leaf.v", LEAF);
    write(
        &dir,
        "models/clock.inc",
        ".if (gate_level == 1)\n.hdl \"../netlist/top_gates.v\"\n.else\n\
         .hdl \"../rtl/top.v\"\n.endif\n.hdl \"../lib/leaf.v\"\n",
    );
    write(
        &dir,
        "deck.cir",
        &format!(
            "false branches\n.param gate_level=0\n.if 0\n.hdl \"absent.va\"\n.endif\n\
             .include \"models/clock.inc\"\n{CIRCUIT}"
        ),
    );
    let deck = dir.join("deck.cir");
    assert_clock(&assert_same_transient(&deck, "q"));
    assert_clock(&assert_same_transient_on(&deck, "q", headless_run));
}

/// A two-terminal resistor; an instance with three nodes is refused when
/// the circuit elaborates, at the line that wrote the instance.
const VRES: &str = "`include \"disciplines.vams\"\nmodule vres(p, n);\n  inout p, n;\n  \
                    electrical p, n;\n  analog I(p, n) <+ V(p, n) / 1k;\nendmodule\n";

/// A refusal of an instance an included file writes names that file and
/// line on the prepared routes, as the CLI names it, one file deep and two.
#[test]
fn a_refusal_in_an_included_file_names_the_file_and_line_the_cli_names() {
    let dir = test_dir("prepared-included-refusal");
    write(&dir, "vres.va", VRES);
    write(
        &dir,
        "sub/one.inc",
        "* one file deep\nR1 a 0 1k\nX1 a 0 0 vres\n",
    );
    write(
        &dir,
        "sub/two.inc",
        "* two files deep\nR2 a 0 1k\n.include \"deeper.inc\"\n",
    );
    write(&dir, "sub/deeper.inc", "* the instance\nX2 a 0 0 vres\n");
    for (deck, include, file, line) in [
        ("one.cir", "sub/one.inc", "sub/one.inc", 3),
        ("two.cir", "sub/two.inc", "sub/deeper.inc", 2),
    ] {
        write(
            &dir,
            deck,
            &format!(
                "included refusal\n.hdl \"vres.va\"\nV1 a 0 1\n.include \"{include}\"\n\
                 .tran 1n 2n\n.end\n"
            ),
        );
        let origin = dir.join(deck);
        let cli = common::run_rspice(&["run", origin.to_str().expect("a UTF-8 path")]);
        assert!(
            !cli.status.success(),
            "{deck}: the CLI refuses the instance"
        );
        let cli = String::from_utf8_lossy(&cli.stderr);
        let site = rspice_core::netlist::NetlistSourceLocation::in_file(
            dir.join(file).canonicalize().expect("the included file"),
            line,
        )
        .to_string();
        assert!(cli.contains(&site), "{deck}: the CLI names {site}: {cli}");
        for (route, tasks) in [
            ("prepared", prepared_manual_tasks(&origin)),
            ("headless", headless_tasks(&origin)),
        ] {
            let error = try_run_tasks(tasks).expect_err("the route refuses the instance");
            let SimulationError::Elaboration { location, .. } = &*error else {
                panic!("{deck} {route}: an elaboration refusal, got {error:?}");
            };
            assert_eq!(location.as_deref(), Some(site.as_str()), "{deck} {route}");
            assert!(
                cli.contains(&error.to_string()),
                "{deck} {route}: the CLI said {cli}; the route said {error}"
            );
        }
    }
}

/// A syntax error in an included file names that file and line on the
/// prepared manual-deck route, as the CLI names it, one file deep and two.
#[test]
fn a_syntax_error_in_an_included_file_names_the_file_and_line_the_cli_names() {
    let dir = test_dir("prepared-included-syntax");
    write(
        &dir,
        "sub/one.inc",
        "* one file deep\nR1 a 0 1k\nR2 a 0 zz=\n",
    );
    write(
        &dir,
        "sub/two.inc",
        "* two files deep\nR3 a 0 1k\n.include \"deeper.inc\"\n",
    );
    write(&dir, "sub/deeper.inc", "* the card\nR4 a 0 zz=\n");
    for (deck, include, file, line) in [
        ("one.cir", "sub/one.inc", "sub/one.inc", 3),
        ("two.cir", "sub/two.inc", "sub/deeper.inc", 2),
    ] {
        write(
            &dir,
            deck,
            &format!("included syntax\nV1 a 0 1\n.include \"{include}\"\n.op\n.end\n"),
        );
        let origin = dir.join(deck);
        let cli = common::run_rspice(&["run", origin.to_str().expect("a UTF-8 path")]);
        assert!(!cli.status.success(), "{deck}: the CLI refuses the card");
        let cli = String::from_utf8_lossy(&cli.stderr);
        let site = rspice_core::netlist::NetlistSourceLocation::in_file(
            dir.join(file).canonicalize().expect("the included file"),
            line,
        );
        let said = format!("Syntax error at line {line}: {site}: ");
        assert!(cli.contains(&said), "{deck}: the CLI says {said}: {cli}");
        let error = prepared_manual_snapshot(&origin).expect_err("the route refuses the card");
        let tail = cli[cli.find(&said).expect("found above")..].trim_end();
        assert!(
            error.message().contains(tail),
            "{deck}: the CLI said {tail}; the route said {error}"
        );
    }
}

/// A deck that places one of ngspice's two models that run an outside program
/// is refused before anything is solved, by the CLI's `run` and `check` and by
/// the prepared route: at the A-card, in the file that wrote it, in the same
/// words. The refusal is of a capability, not of a mistake in the deck.
#[test]
fn a_model_that_runs_an_outside_program_is_refused_alike_on_every_route() {
    let dir = test_dir("prepared-outside-program");
    for (model, card, parameter) in [
        ("d_cosim", "[clk] [q] null m", "simulation=\"ivlng\""),
        (
            "d_process",
            "[clk] clk null [q] m",
            "process_file=\"worker\"",
        ),
    ] {
        let part = format!("{model}.inc");
        write(
            &dir,
            &part,
            &format!("* the part\n.model m {model}({parameter})\na1 {card}\n"),
        );
        let deck = format!("{model}.cir");
        write(
            &dir,
            &deck,
            &format!(
                "outside program\nv1 a 0 1\nr1 a 0 1k\n.model up d_pullup\naup clk up\n\
                 .include \"{part}\"\n.tran 1n 10n\n.end\n"
            ),
        );
        let origin = dir.join(&deck);
        let site = rspice_core::netlist::NetlistSourceLocation::in_file(
            dir.join(&part).canonicalize().expect("the included file"),
            3,
        )
        .to_string();
        let instance = format!("for 'A1': in ngspice, the code model {model} takes its outputs");
        let said = [
            site.as_str(),
            instance.as_str(),
            "RSpice runs no outside program",
            "load",
            ".hdl \"<file>.v\"",
            "with an X-card",
        ];
        for command in ["run", "check"] {
            let output = common::run_rspice(&[command, origin.to_str().expect("a UTF-8 path")]);
            assert_eq!(
                output.status.code(),
                Some(69),
                "{command} {deck}: {output:?}"
            );
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            for words in said {
                assert!(text.contains(words), "{command} {deck}: no {words}: {text}");
            }
        }
        let error = prepared_manual_snapshot(&origin).expect_err("the route refuses the deck");
        for words in said {
            assert!(
                error.message().contains(words),
                "{deck}: no {words}: {error}"
            );
        }
    }
}

/// The samples of the CLI's signal `name`.
fn cli_signal(cli: &serde_json::Value, name: &str) -> Vec<f64> {
    let signal = cli["signals"]
        .as_array()
        .expect("the CLI's signals")
        .iter()
        .find(|signal| signal["descriptor"]["canonicalName"] == name)
        .unwrap_or_else(|| panic!("the CLI has no {name}"));
    reals(&signal["values"]["samples"])
}

/// `pre_set` gives a circuit its own bridge before it is loaded, and a plain
/// `set` comes too late for the circuit it names. ngspice-46 holds the mixed
/// node at 3 V and at 5 V, its default bridge's high level.
#[test]
fn a_bridge_template_reaches_the_circuit_through_pre_set_on_every_route() {
    let dir = test_dir("prepared-bridge-template");
    for (command, high) in [("pre_set", 3.0), ("set", 5.0)] {
        write(
            &dir,
            &format!("{command}.cir"),
            &format!(
                "bridge template\n.param vcc=5\nrload mix 0 1k\n.model pull d_pullup\n\
                 apull mix pull\n.control\n{command} auto_bridge_d_out =\n\
                 + ( \".model gd dac_bridge(out_low = -1 out_high = 3 t_rise=%gn)\"\n\
                 +   \"ag%d [ %s ] [ %s ] gd\" 1 )\ntran 1n 20n\n.endc\n.end\n"
            ),
        );
        let deck = dir.join(format!("{command}.cir"));
        let cli = cli_signal(&cli_run(&deck), "v(mix)");
        for mixed in &cli {
            assert!((mixed - high).abs() < 1e-9, "{command}: {mixed}");
        }
        let prepared = prepared_manual_run(&deck);
        let [SimulationResult::Transient { waveforms, .. }] = prepared.as_slice() else {
            panic!("one transient, saw {} results", prepared.len());
        };
        let mixed = &waveforms["MIX"].y_values;
        same_bits(command, &cli, &mixed.read_whole().expect("engine samples"));
        // `run_to_json` runs quietly, so ask again for the warnings.
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rspice"))
            .arg("run")
            .arg(&deck)
            .arg("-o")
            .arg(deck.with_extension("said.json"))
            .output()
            .expect("run the CLI");
        passed(&output);
        let said = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            said.contains("'set' does not change 'auto_bridge_d_out'"),
            command == "set",
            "{said}"
        );
    }
}

/// The bridge files beside a deck, a part family's own and one a template
/// includes, reach every route, and the files they include in turn. A family
/// without a file takes the default bridge. The levels are ngspice-46's.
#[test]
fn a_bridge_file_beside_the_deck_reaches_the_circuit_on_every_route() {
    let dir = test_dir("prepared-bridge-file");
    for (name, high) in [("bridge_fam_d_out.subcir", "2.2"), ("own.sub", "1.7")] {
        let subcircuit = name.trim_end_matches(".subcir").trim_end_matches(".sub");
        write(
            &dir,
            &format!("{subcircuit}.inc"),
            &format!(".param high={high}\n"),
        );
        write(
            &dir,
            name,
            &format!(
                ".include {subcircuit}.inc\n.subckt {subcircuit} d a vcc=5\n\
                 .model dd dac_bridge(out_low=0 out_high={{high}})\nab [d] [a] dd\n\
                 .ends\n"
            ),
        );
    }
    let own = "pre_set auto_bridge_d_out = ( \".include own.sub\" \"xb%d %s %s own\" 1 )";
    for (deck, family, script, expected) in [
        ("family.cir", "fam", "", 2.2),
        ("starred.cir", "*fam", "", 5.0),
        ("other.cir", "other", "", 5.0),
        ("template.cir", "", own, 1.7),
        ("both.cir", "fam", own, 2.2),
    ] {
        write(
            &dir,
            deck,
            &format!(
                "bridge file\n.param vcc=5\nrload mix 0 1k\n\
                 .model low d_pulldown\nalow off low\n\
                 .model inv d_inverter(family=\"{family}\")\nainv off mix inv\n.control\n{script}\n\
                 .endc\n.tran 1n 20n\n.end\n"
            ),
        );
        let deck = dir.join(deck);
        let cli = cli_signal(&cli_run(&deck), "v(mix)");
        for mixed in &cli {
            assert!(
                (mixed - expected).abs() < 1e-9,
                "{family} {script}: {mixed}"
            );
        }
        let prepared = prepared_manual_run(&deck);
        let [SimulationResult::Transient { waveforms, .. }] = prepared.as_slice() else {
            panic!("one transient, saw {} results", prepared.len());
        };
        let mixed = &waveforms["MIX"].y_values;
        same_bits(family, &cli, &mixed.read_whole().expect("engine samples"));
    }
}

/// A plain `set` of the gates' delay type counts on every route: the 3 ns
/// pulse an inverter of 5 ns passes without it is swallowed, as in ngspice-46.
#[test]
fn a_script_sets_the_gates_delay_type_on_every_route() {
    let dir = test_dir("prepared-delay-type");
    write(
        &dir,
        "deck.cir",
        "delay type\nv1 in 0 pulse(0 5 10n 0.1n 0.1n 3n 100n)\nabr [in] [ind] adc\n\
         .model adc adc_bridge(in_low=2 in_high=3)\nainv ind outd inv\n\
         .model inv d_inverter(rise_delay=5n fall_delay=5n)\nabo [outd] [out] dac\n\
         .model dac dac_bridge(out_low=0 out_high=5)\nrl out 0 1k\n.control\n\
         set digital_delay_type=1\ntran 0.1n 40n\n.endc\n.end\n",
    );
    let deck = dir.join("deck.cir");
    let cli = cli_signal(&cli_run(&deck), "v(out)");
    assert!(cli.iter().all(|out| (out - 5.0).abs() < 1e-6));
    let prepared = prepared_manual_run(&deck);
    let [SimulationResult::Transient { waveforms, .. }] = prepared.as_slice() else {
        panic!("one transient, saw {} results", prepared.len());
    };
    let out = &waveforms["OUT"].y_values;
    same_bits("out", &cli, &out.read_whole().expect("engine samples"));
}

/// A part family's own bridges, each chosen by the family's name as in
/// ngspice's `auto_bridge` examples. The script holds nothing but `pre_set`,
/// so the deck's own analysis runs. ngspice-46 holds the output at 3.3 V,
/// 0.7 V below the supply, until 4 ns after the input passes 1 V, a quarter
/// of the supply, and brings it to 0.9 V over the next nanosecond.
///
/// The family has a name no other test here gives a bridge file: runs in one
/// process that disagree on a family's file are refused while the other solves.
#[test]
fn a_part_family_takes_its_own_bridges_on_every_route() {
    let dir = test_dir("prepared-bridge-family");
    write(
        &dir,
        "deck.cir",
        "part family\n.param vcc=4\nvin in 0 pulse(0 4 10n 10n 10n 40n 100n)\n\
         .model nand1 d_nand(rise_delay=2n fall_delay=3n family=\"lv\")\n\
         anand [in in] out nand1\nrout out 0 1k\n.control\n\
         pre_set auto_bridge_lv_d_out =\n\
         + ( \".model auto_da dac_bridge(out_high='%g-0.7' out_low=0.9 t_rise=1n t_fall=1n)\"\n\
         +   \"auto_out%d [ %s ] [ %s ] auto_da\" 1000 )\n\
         pre_set auto_bridge_lv_d_in =\n\
         + ( \".model auto_ad adc_bridge(in_low='%g/4' in_high='%g/4')\"\n\
         +   \"auto_in%d [ %s ] [ %s ] auto_ad\" 1 )\n.endc\n\
         .tran 0.1n 50n\n.end\n",
    );
    let deck = dir.join("deck.cir");
    assert_same_transient(&deck, "");
    let cli = cli_run(&deck);
    let time = reals(&cli["axes"][0]["values"]["values"]);
    let out = cli_signal(&cli, "v(out)");
    for (&time, &out) in time.iter().zip(&out) {
        if time < 16.5e-9 {
            assert!((out - 3.3).abs() < 1e-9, "{time:e}: {out}");
        } else if time > 17.55e-9 {
            assert!((out - 0.9).abs() < 1e-9, "{time:e}: {out}");
        }
    }
}

/// Counts the rising edges of `clk`, read from the analog node it is wired
/// to through the default A/D, and toggles `q` onto the default D/A at each.
const EDGE_COUNTER: &str = "`include \"disciplines.vams\"\n`timescale 1ns/1ps\n\
module edge_counter(clk, q, nd);\n  input clk; wire clk;\n  output q; reg q;\n  \
output nd; electrical nd;\n  integer cnt;\n  initial begin cnt = 0; q = 0; end\n  \
always @(posedge clk) begin cnt = cnt + 1; q = ~q; end\n  analog V(nd) <+ cnt;\nendmodule\n";

/// An analog `cross` on the same node and threshold. Its 1e-30 s time
/// tolerance lands each event at the first instant past its root the solver
/// can take, so the solver samples the A/D's input on both sides of every
/// root of the sine.
const TIGHT_CROSS: &str = "`include \"disciplines.vams\"\n\
module tight_cross(x, na);\n  input x; electrical x; output na; electrical na; integer ca;\n  \
analog begin\n    @(initial_step) ca = 0;\n    \
@(cross(V(x) - 0.9, +1, 1e-30, 1e-3)) ca = ca + 1;\n    V(na) <+ ca;\n  end\nendmodule\n";

/// The digital events of `node` in the CLI's result, as (time, state).
fn cli_events(cli: &serde_json::Value, node: &str) -> Vec<(f64, String)> {
    cli["payload"]["digitalTraces"]
        .as_array()
        .expect("the CLI's digital traces")
        .iter()
        .find(|trace| {
            trace["nodeName"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(node))
        })
        .unwrap_or_else(|| panic!("no digital trace of {node}"))["points"]
        .as_array()
        .expect("points")
        .iter()
        .map(|point| {
            let time = point["time"].as_f64().expect("a time");
            (time, point["state"].as_str().expect("a state").to_owned())
        })
        .collect()
}

/// One process execution per clock edge. `x` is 0.9 + 1.2 sin(2 pi 10 MHz
/// t), so it rises through the A/D's 0.9 V threshold at every 100 ns from
/// time zero: 101 rising edges up to 10.01 us, each counted once and each
/// toggling `q` once, at that edge's instant. The tight analog crossing on
/// the same node made the solver land on a chord's estimate of a root 0.95
/// ps short of it, where the A/D published the edge, took it back at the
/// next sample and published it again at the root: 102 counts.
#[test]
fn every_clock_edge_runs_its_process_once_under_a_tight_analog_crossing() {
    let dir = test_dir("one-execution-per-edge");
    write(&dir, "counter.vams", EDGE_COUNTER);
    write(&dir, "cross.vams", TIGHT_CROSS);
    write(
        &dir,
        "deck.cir",
        "one execution per edge\n.hdl \"counter.vams\"\n.hdl \"cross.vams\"\n\
         .param vcc=1.8\nvs x 0 sin(0.9 1.2 10meg)\nxa x na tight_cross\n\
         xr x q nd edge_counter\nrq q 0 1k\n.tran 1n 10.02u\n.end\n",
    );
    let cli = cli_run(&dir.join("deck.cir"));
    let rises: Vec<f64> = cli_events(&cli, "x")
        .into_iter()
        .filter(|(_, state)| state == "one")
        .map(|(time, _)| time)
        .collect();
    let toggles: Vec<f64> = cli_events(&cli, "q")
        .into_iter()
        .skip(1)
        .map(|(time, _)| time)
        .collect();
    assert_eq!(rises.len(), 101, "one rise per 100 ns: {rises:?}");
    assert_eq!(toggles, rises, "q toggles once at each rise");
    for (index, rise) in rises.iter().enumerate().skip(1) {
        let root = index as f64 * 100.0e-9;
        assert!((rise - root).abs() < 1.0e-12, "rise {index} at {rise:e}");
    }
    let count = cli["signals"]
        .as_array()
        .expect("the CLI's signals")
        .iter()
        .find(|signal| signal["descriptor"]["canonicalName"].as_str() == Some("v(nd)"))
        .map(|signal| reals(&signal["values"]["samples"]))
        .expect("v(nd)");
    assert_eq!(
        count.last().copied(),
        Some(101.0),
        "every edge counted once"
    );
}

/// A timer sample-and-hold slewed toward each sample: the corpus's C8 `sh`
/// rung, written out.
const SAMPLE_SLEW: &str = "`include \"disciplines.vams\"\n\
    module sh_slew(in, out);\n  input in; output out; electrical in, out;\n  \
    real s;\n  analog begin\n    @(initial_step) s = 0.0;\n    \
    @(timer(0.5e-6, 1e-6)) s = V(in);\n    V(out) <+ slew(s, 1e6, -1e6);\n  \
    end\nendmodule\n";

/// A timer samples a 0.1 V/us ramp every 1 us from 0.5 us, and the output
/// slews to each sample at 1 V/us. Sample `k`, taken at `t_k = 0.5 us + k
/// us`, is the ramp there, `s_k = 0.1 V/us * t_k`. The output holds the
/// previous sample up to `t_k`, rises from it at 1 V/us, and settles on `s_k`
/// once it has caught up, 0.05 us after the first sample and 0.1 us after
/// each later one. The output is piecewise linear and every corner is a
/// breakpoint (the timer's instants and slew's catch-up corners), so
/// interpolating the output between accepted points reads it exactly.
#[test]
fn a_timer_sample_slews_to_its_closed_form() {
    let dir = test_dir("timer-sample-slew");
    write(&dir, "sh.va", SAMPLE_SLEW);
    write(
        &dir,
        "deck.cir",
        "timer sample slewed\n.hdl \"sh.va\"\nvin in 0 pwl(0 0 10u 1)\n\
         xsh in out sh_slew\n.tran 10n 10u\n.end\n",
    );
    let cli = cli_run(&dir.join("deck.cir"));
    let time = reals(&cli["axes"][0]["values"]["values"]);
    let out = cli["signals"]
        .as_array()
        .expect("the CLI's signals")
        .iter()
        .find(|signal| signal["descriptor"]["canonicalName"].as_str() == Some("v(out)"))
        .map(|signal| reals(&signal["values"]["samples"]))
        .expect("v(out)");
    let at = |t: f64| {
        let right = time.partition_point(|&point| point < t);
        if time[right] == t {
            return out[right];
        }
        let left = right - 1;
        out[left] + (out[right] - out[left]) * (t - time[left]) / (time[right] - time[left])
    };
    let closed = |t: f64| {
        let mut held = 0.0;
        for k in 0..10 {
            let sample_at = 0.5e-6 + k as f64 * 1.0e-6;
            if t <= sample_at {
                break;
            }
            let sample = 1.0e5 * sample_at;
            held = sample.min(held + 1.0e6 * (t - sample_at));
        }
        held
    };
    for k in 0..10 {
        let sample_at = 0.5e-6 + k as f64 * 1.0e-6;
        for offset in [-0.2e-6, 0.0, 0.01e-6, 0.03e-6, 0.07e-6, 0.3e-6] {
            let t = sample_at + offset;
            let (got, want) = (at(t), closed(t));
            assert!(
                (got - want).abs() <= 1.0e-12,
                "out at {t:e} s is {got} V, the closed form {want} V"
            );
        }
    }
}

//=============================================================================
// Periodic scattering
//=============================================================================

/// A diode the LO pumps, between two 50 ohm ports at 290 K.
const PUMPED_PORTS: &str = "pumped ports\n\
VVLO lo 0 SIN(0.6 0.3 1Meg 0 0 0)\n\
R0 lo a 100\n\
D1 a 0 dm\n\
R1 p1 a 50\n\
R2 a p2 50\n\
PP1 p1 0 PORT=1 Z0=50 NOISETEMP=290 DC 0\n\
PP2 p2 0 PORT=2 Z0=50 NOISETEMP=290 DC 0\n\
.model dm d(is=1e-14 cjo=1p)\n";

/// The same circuit in Spectre.
const SPECTRE_PUMPED_PORTS: &str = "simulator lang=spectre\n\
VLO (lo 0) vsource type=sine ampl=0.3 freq=1M sinedc=0.6 fundname=\"flo\"\n\
R0 (lo a) resistor r=100\n\
D1 (a 0) dm\n\
R1 (p1 a) resistor r=50\n\
R2 (a p2) resistor r=50\n\
P1 (p1 0) port num=1\n\
P2 (p2 0) port num=2\n\
model dm diode is=1e-14 cjo=1p\n";

/// Traces by name, as (real, imaginary) samples, and the offsets they are at.
type Traces = (Vec<f64>, HashMap<String, Vec<(f64, f64)>>);

/// Every trace of the periodic S-parameter document `rspice run` writes for
/// `deck` as its `artifact`, by its display name: the canonical name is
/// folded to lower case.
fn cli_traces(deck: &Path, artifact: &str) -> Traces {
    let output = deck.with_extension("json");
    passed(&run_to_json(deck, &output));
    let stem = output
        .file_stem()
        .expect("an output stem")
        .to_string_lossy();
    let path = output.with_file_name(format!("{stem}.{artifact}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let document = AnalysisResultDocument::from_json(&text).expect("the CLI's document reads");
    let AxisValues::Real { values: offsets } = document.axes()[0].values() else {
        panic!("{artifact}: a real offset axis");
    };
    let traces = document
        .signals()
        .iter()
        .map(|signal| {
            let name = signal.descriptor().display_name().to_owned();
            let samples = match signal.values() {
                SeriesValues::Real { samples } => samples
                    .iter()
                    .map(|sample| (sample.expect("a value at every offset"), 0.0))
                    .collect(),
                SeriesValues::Complex { samples } => samples
                    .iter()
                    .map(|sample| {
                        let sample = sample.expect("a value at every offset");
                        (sample.real, sample.imaginary)
                    })
                    .collect(),
                SeriesValues::Logic { .. } => panic!("{artifact}: {name} is a logic trace"),
            };
            (name, samples)
        })
        .collect();
    (offsets.clone(), traces)
}

/// Every trace of the periodic S-parameter result the prepared route
/// publishes for `deck`, under the name the CLI's document gives it: a
/// trace between the zero sidebands has its plain name.
fn prepared_traces(deck: &Path) -> Traces {
    let results = prepared_manual_run(deck);
    let (offsets, waveforms) = results
        .iter()
        .find_map(|result| match result {
            SimulationResult::Ac {
                frequencies,
                waveforms,
                ..
            } if waveforms.contains_key("S21") => Some((frequencies, waveforms)),
            _ => None,
        })
        .expect("the prepared route publishes the network");
    let traces = waveforms
        .iter()
        .map(|(name, wave)| {
            let name = name.strip_suffix("[k=+0,m=+0]").unwrap_or(name).to_owned();
            let samples = (0..wave.y_values.len())
                .map(|index| {
                    (
                        wave.y_values
                            .sample(index)
                            .expect("a value at every offset"),
                        wave.y_imag
                            .as_ref()
                            .map_or(0.0, |imaginary| imaginary[index]),
                    )
                })
                .collect();
            (name, samples)
        })
        .collect();
    (offsets.clone(), traces)
}

/// `got` has the traces of `want`, and no others, each to 1e-12 of its own
/// largest magnitude, at the same offsets.
fn assert_same_traces(label: &str, got: &Traces, want: &Traces) {
    assert_eq!(got.0, want.0, "{label}: offsets");
    let mut names = want.1.keys().collect::<Vec<_>>();
    names.sort();
    let mut other = got.1.keys().collect::<Vec<_>>();
    other.sort();
    assert_eq!(other, names, "{label}: trace names");
    for name in names {
        let (got, want) = (&got.1[name], &want.1[name]);
        assert_eq!(got.len(), want.len(), "{label} {name}: sample count");
        let scale = want
            .iter()
            .map(|(re, im)| re.hypot(*im))
            .fold(0.0, f64::max);
        for (index, ((re, im), (want_re, want_im))) in got.iter().zip(want).enumerate() {
            assert!(
                want_re.is_finite() && want_im.is_finite(),
                "{label} {name}[{index}] is finite"
            );
            assert!(
                (re - want_re).hypot(im - want_im) <= 1e-12 * scale,
                "{label} {name}[{index}]: {re}{im:+}j, wanted {want_re}{want_im:+}j"
            );
        }
    }
}

/// A `.PSP` card, its noise read between two sidebands with the image
/// across, and a `.HBSP` card, its unused terminations at their ports'
/// temperatures: the CLI's document has every coefficient, noise wave and
/// noise parameter the prepared route publishes, to 1e-12.
#[test]
fn a_periodic_scattering_card_gives_the_numbers_the_prepared_route_gives() {
    for (label, cards, artifact) in [
        (
            "psp",
            ".PSS FUND=1Meg\n\
             .PSP LIN 3 10k 100k MAXSIDEBAND=1 DONOISE=YES NOISEIN=1 NOISEOUT=2 \
             NOISEINSIDEBAND=1 IMAGESIDEBAND=-1\n",
            "psp-001",
        ),
        (
            "hbsp",
            ".HB 1Meg HARMS=8 SOURCE1=VVLO\n\
             .HBSP LIN 3 10k 100k MAXSIDEBAND=1 DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=290 \
             TUNUSED=PORTS FROM=HB\n",
            "hbsp-001",
        ),
    ] {
        let dir = test_dir(&format!("prepared_route_{label}"));
        write(
            dir.path(),
            "deck.cir",
            &format!("{PUMPED_PORTS}{cards}.end\n"),
        );
        let deck = dir.path().join("deck.cir");
        let cli = cli_traces(&deck, artifact);
        // Two ports at three sidebands: 36 coefficients and 36 noise waves.
        let expected = ["S21", "S21[k=+1,m=-1]", "Cw2_1", "Cw2_1[k=+1,m=+0]", "PN_F"];
        for name in expected {
            assert!(cli.1.contains_key(name), "{label}: the CLI keeps {name}");
        }
        assert_eq!(
            cli.1.keys().filter(|name| name.starts_with('S')).count(),
            36,
            "{label}"
        );
        assert_eq!(
            cli.1.contains_key("PN_Fdsb"),
            label == "psp",
            "{label}: a double-sideband noise factor only with an image"
        );
        assert_same_traces(label, &cli, &prepared_traces(&deck));
    }
}

/// A Spectre `psp` and `hbsp`, which compute port noise unless they say
/// otherwise, run through `rspice run` to the document of the SPICE cards
/// they state.
#[test]
fn a_spectre_periodic_scattering_deck_runs_through_the_cli_as_its_spice_cards() {
    let noise = "MAXSIDEBAND=2 DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=290 TUNUSED=PORTS";
    for (label, spectre, spice, artifact) in [
        (
            "psp",
            "pss1 pss fund=1M\n\
             psp1 psp start=10k stop=100k lin=3 portharmsvec=[0 0] maxsideband=2\n"
                .to_owned(),
            format!(".PSS FUND=1Meg\n.PSP LIN 4 10k 100k {noise}\n"),
            "psp-001",
        ),
        (
            "hbsp",
            "hb1 hb funds=[\"flo\"] maxharms=[8]\n\
             hsp1 hbsp start=10k stop=100k lin=3 maxsideband=2 portharmsvec=[0 0]\n"
                .to_owned(),
            format!(".HB 1Meg HARMS=8 SOURCE1=VVLO\n.HBSP LIN 4 10k 100k {noise} FROM=HB\n"),
            "hbsp-001",
        ),
    ] {
        let dir = test_dir(&format!("spectre_{label}"));
        write(
            dir.path(),
            "spectre.scs",
            &format!("{SPECTRE_PUMPED_PORTS}{spectre}"),
        );
        write(
            dir.path(),
            "spice.cir",
            &format!("{PUMPED_PORTS}{spice}.end\n"),
        );
        let lowered = cli_traces(&dir.path().join("spectre.scs"), artifact);
        let written = cli_traces(&dir.path().join("spice.cir"), artifact);
        for name in [
            "S21[k=+2,m=-2]",
            "Cw2_1",
            "PN_F",
            "PN_Fmin",
            "PN_Rn",
            "PN_Sopt",
        ] {
            assert!(
                lowered.1.contains_key(name),
                "{label}: the Spectre deck keeps {name}"
            );
        }
        assert_same_traces(&format!("Spectre {label}"), &lowered, &written);
    }
}
