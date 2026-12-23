//! Sealing code-model data files into prepared runs.

use super::*;
use crate::execution::{
    HeadlessRunInput, HeadlessSourceResolver, HeadlessTaskRequest, PreparedRunAuthorization,
    PreparedRunSnapshot, prepare_headless_run,
};
use crate::execution_options::SpecExecutionOptions;
use crate::preparation::QueuedAnalysis;
use crate::results::SimulationResult;
use crate::runner::SimulationRunner;
use rspice_core::NoAbort;
use rspice_core::xspice::DigitalValue;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_vocabulary::product::AnalysisInstanceId;
use std::time::{Duration, Instant};

/// A directory of its own for one test's deck and data files.
struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("rspice-data-files-{}", AnalysisInstanceId::new()));
        std::fs::create_dir(&directory).unwrap();
        Self(directory)
    }

    fn write(&self, name: &str, contents: &str) {
        std::fs::write(self.0.join(name), contents).unwrap();
    }

    fn deck(&self) -> PathBuf {
        self.0.join("circuit.cir")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn transient(stop_time: f64) -> HeadlessTaskRequest {
    let spec = AnalysisSpec::Transient {
        stop_time,
        step_time: stop_time / 100.0,
        start_time: 0.0,
        max_timestep: Some(stop_time / 100.0),
        uic: false,
    };
    HeadlessTaskRequest {
        instance_id: AnalysisInstanceId::new(),
        label: "Transient".into(),
        dependencies: Vec::new(),
        analysis: QueuedAnalysis {
            spec,
            config: None,
            spec_options: SpecExecutionOptions::default(),
            analysis_line: format!(".tran {} {stop_time}", stop_time / 100.0),
            numeric_override: None,
        },
    }
}

/// Prepare `source` as the native deck `circuit.cir` of `fixture`, as
/// `rspice study` prepares a study's circuit.
fn prepare(
    fixture: &Fixture,
    source: &str,
    task: &HeadlessTaskRequest,
) -> Result<PreparedRunSnapshot, crate::execution::HeadlessPreparationError> {
    fixture.write("circuit.cir", source);
    let deck = fixture.deck();
    let mut input = HeadlessRunInput::new(source, &deck, vec![task.clone()]);
    input.resolver = HeadlessSourceResolver::Native {
        include_search_paths: Vec::new(),
    };
    prepare_headless_run(input, &NoAbort)
}

fn execute(snapshot: PreparedRunSnapshot) -> SimulationResult {
    solve(snapshot).unwrap()
}

fn solve(snapshot: PreparedRunSnapshot) -> Result<SimulationResult, crate::error::SimulationError> {
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .unwrap();
    let mut pending = dispatch.into_tasks();
    let task = pending.pop_front().unwrap();
    let mut runner = SimulationRunner::new();
    runner
        .start_prepared(
            task.resolve_dependency_artifacts(&Default::default())
                .unwrap(),
            false,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(result) = runner.poll_result() {
            return result;
        }
        assert!(Instant::now() < deadline, "prepared task did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Each change of digital node `node`: its time, bit for bit, and its value.
fn changes(result: &SimulationResult, node: &str) -> Vec<(u64, u8)> {
    let SimulationResult::Transient { events, .. } = result else {
        panic!("transient result")
    };
    events
        .digital
        .iter()
        .find(|history| history.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no history of {node}: {:?}", events.digital))
        .points
        .iter()
        .map(|point| (point.time_s.to_bits(), point.value_code))
        .collect()
}

fn level(bit: bool) -> u8 {
    if bit {
        DigitalValue::one().event_code()
    } else {
        DigitalValue::zero().event_code()
    }
}

/// A deck whose `d_source` reads `file`. Tests run side by side in one
/// process, where a path is registered for one set of bytes at a time, so
/// each names its own.
fn d_source(file: &str) -> String {
    format!(
        "d_source stimulus\nV1 in 0 1\nR1 in 0 1k\na_src [d] src\n\
         .model src d_source (input_file=\"{file}\")\n.end\n"
    )
}

/// The rows of the stimulus file reach the event net through a prepared run,
/// and it is the bytes preparation read that it replays: the file is
/// rewritten before the run solves.
#[test]
fn a_d_source_replays_the_file_preparation_sealed() {
    let fixture = Fixture::new();
    fixture.write("replayed.txt", "0 0s\n1n 1s\n2n 0s\n");
    let task = transient(3e-9);
    let snapshot = prepare(&fixture, &d_source("replayed.txt"), &task).unwrap();
    assert_eq!(
        snapshot.metadata().sealed_data_files,
        vec![std::fs::canonicalize(fixture.0.join("replayed.txt")).unwrap()]
    );
    fixture.write("replayed.txt", "0 1s\n");
    let result = execute(snapshot);
    assert_eq!(
        changes(&result, "d"),
        [(0.0f64, false), (1e-9, true), (2e-9, false)]
            .map(|(time, bit)| (time.to_bits(), level(bit)))
    );
}

/// A `d_vcd` replays its dump onto the event net at exactly the times the
/// VCD reader gives its ticks, through a prepared run.
#[test]
fn a_d_vcd_replays_its_dump_through_a_prepared_run() {
    let fixture = Fixture::new();
    let mut vcd = String::from(
        "$timescale 1ps $end\n$scope module tb $end\n$var wire 1 ! clk $end\n$upscope $end\n\
         $enddefinitions $end\n#0\n$dumpvars\n0!\n$end\n",
    );
    for tick in 1..=4u64 {
        vcd.push_str(&format!("#{}\n{}!\n", tick * 500, tick % 2));
    }
    fixture.write("clk.vcd", &vcd);
    let document =
        rspice_core::io::parse_vcd_bytes_with_limits(vcd.as_bytes(), Default::default()).unwrap();
    let expected: Vec<(u64, u8)> = document.signals[0]
        .changes
        .iter()
        .enumerate()
        .map(|(index, change)| {
            let time = document.timescale.seconds_at_tick(change.tick).unwrap();
            (time.to_bits(), level(index % 2 == 1))
        })
        .collect();
    let source = "d_vcd stimulus\nV1 in 0 1\nR1 in 0 1k\na_stim [clk] vstim\n\
                  .model vstim d_vcd (file=\"clk.vcd\" signals=\"tb.clk\")\n.end\n";
    let snapshot = prepare(&fixture, source, &transient(3e-9)).unwrap();
    std::fs::remove_file(fixture.0.join("clk.vcd")).unwrap();
    assert_eq!(changes(&execute(snapshot), "clk"), expected);
}

/// A `.VEC` file is sealed like a code model's: the run solved after the
/// file is gone drives its input from the sealed bytes and checks its
/// expected output against them, with the one mismatch the file plants.
#[test]
fn a_vector_file_drives_and_checks_through_a_prepared_run() {
    let fixture = Fixture::new();
    // Input a rises over 10..11 ns; output b follows it. The row at 18 ns
    // expects b low, where it is 1.8 V.
    fixture.write(
        "sealed-drive.vec",
        "radix 1 1\nvname a b\nio i o\ntunit ns\nvih 1.8\nvil 0\ntrise 1\n\
         0 0 0\n10 1 0\n15 1 1\n18 1 0\n",
    );
    let source = "vec stimulus\nR1 a b 1\nR2 b 0 1meg\n.vec 'sealed-drive.vec'\n.end\n";
    let snapshot = prepare(&fixture, source, &transient(20e-9)).unwrap();
    std::fs::remove_file(fixture.0.join("sealed-drive.vec")).unwrap();
    let SimulationResult::Transient {
        waveforms, checks, ..
    } = execute(snapshot)
    else {
        panic!("transient result")
    };
    let a = waveforms
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("a"))
        .map(|(_, waveform)| &waveform.y_values)
        .unwrap_or_else(|| panic!("V(a) in {:?}", waveforms.keys()));
    assert_eq!(
        (
            a.read_whole().unwrap().first(),
            a.read_whole().unwrap().last()
        ),
        (Some(&0.0), Some(&1.8))
    );
    let violations: Vec<_> = checks
        .assertions
        .iter()
        .flat_map(|report| &report.violations)
        .collect();
    assert_eq!(violations.len(), 1, "{:?}", checks.assertions);
    assert!(
        checks
            .assertions
            .iter()
            .all(|report| report.name == "sealed-drive.vec"),
        "{:?}",
        checks.assertions
    );
}

/// The file's bytes are part of the run's identity: the same bytes prepare
/// the same run, and an edited file a different one.
#[test]
fn an_edited_data_file_is_a_different_run() {
    let fixture = Fixture::new();
    let task = transient(3e-9);
    let source = d_source("edited.txt");
    fixture.write("edited.txt", "0 0s\n1n 1s\n");
    let first = prepare(&fixture, &source, &task).unwrap();
    let again = prepare(&fixture, &source, &task).unwrap();
    fixture.write("edited.txt", "0 0s\n1n 0s\n");
    let edited = prepare(&fixture, &source, &task).unwrap();
    assert_eq!(first.digest(), again.digest());
    assert_ne!(first.digest(), edited.digest());
    assert_eq!(first.executable_netlist(), edited.executable_netlist());
}

/// A file the deck names but preparation cannot read is refused there,
/// naming the instance, the parameter and the path.
#[test]
fn a_missing_data_file_is_refused_at_preparation() {
    let fixture = Fixture::new();
    let error = prepare(&fixture, &d_source("missing.txt"), &transient(3e-9))
        .expect_err("a missing stimulus file is refused")
        .to_string();
    for named in ["'A_SRC'", "input_file=\"missing.txt\"", "cannot be read"] {
        assert!(error.contains(named), "{named}: {error}");
    }
}

/// The schema default names a file too, though the deck spells none.
#[test]
fn a_defaulted_data_file_is_sealed_as_well() {
    let fixture = Fixture::new();
    let source = "default stimulus\nV1 in 0 1\nR1 in 0 1k\na_src [d] src\n\
                  .model src d_source\n.end\n";
    let error = prepare(&fixture, source, &transient(3e-9))
        .expect_err("the default source.txt is missing")
        .to_string();
    assert!(error.contains("source.txt"), "{error}");
    fixture.write("source.txt", "0 1s\n");
    let snapshot = prepare(&fixture, source, &transient(3e-9)).unwrap();
    assert_eq!(
        changes(&execute(snapshot), "d"),
        [(0.0f64.to_bits(), level(true))]
    );
}

/// Preparing a run holds its files only while a check builds a deck, and a
/// plain transient builds none: a run whose file another running simulation
/// holds with other bytes prepares, and only its solve is refused until that
/// simulation lets the path go.
#[test]
fn a_run_solving_other_bytes_does_not_refuse_preparation() {
    let fixture = Fixture::new();
    let path = "contended.txt";
    let solving = PreparedDataFiles {
        files: vec![SealedDataFile {
            path: path.into(),
            contents: "0 1s\n".into(),
            digest: file_digest("0 1s\n"),
            read_from: None,
        }]
        .into(),
        tables: Default::default(),
    };
    let held = solving.hold(ResourceLimits::default()).unwrap();
    fixture.write(path, "0 0s\n1n 1s\n");
    let task = transient(3e-9);
    let refused = prepare(&fixture, &d_source(path), &task)
        .expect("preparation builds no deck, so holds no file");
    let error = solve(refused)
        .expect_err("the solve needs the path another simulation holds")
        .to_string();
    assert!(
        error.contains("held by another running simulation"),
        "{error}"
    );
    drop(held);
    let snapshot = prepare(&fixture, &d_source(path), &task).unwrap();
    assert_eq!(
        changes(&execute(snapshot), "d"),
        [(0.0f64, false), (1e-9, true)].map(|(time, bit)| (time.to_bits(), level(bit)))
    );
}

/// Carried files are checked against their digests, and two runs in one
/// process share a path only while they agree on its bytes.
#[test]
fn held_files_are_shared_only_by_runs_that_agree_on_their_bytes() {
    let sealed = |contents: &str| PreparedDataFiles {
        files: vec![SealedDataFile {
            path: format!("rspice-held-{}.txt", std::process::id()),
            contents: contents.to_owned(),
            digest: file_digest(contents),
            read_from: None,
        }]
        .into(),
        tables: Default::default(),
    };
    let limits = ResourceLimits::default();
    let first = sealed("0 0s\n");
    let held = first.hold(limits).unwrap();
    let again = first.hold(limits).unwrap();
    assert!(sealed("0 1s\n").hold(limits).is_err());
    drop(held);
    assert!(sealed("0 1s\n").hold(limits).is_err());
    drop(again);
    drop(sealed("0 1s\n").hold(limits).unwrap());

    let mut tampered = sealed("0 0s\n");
    Arc::get_mut(&mut tampered.files).unwrap()[0].contents = "0 1s\n".into();
    assert!(tampered.validate(limits).is_err());
    let round_trip: PreparedDataFiles =
        serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();
    assert_eq!(round_trip, first);
}

/// The first and last level `node` takes in a transient result.
fn first_and_last(result: &SimulationResult, node: &str) -> (f64, f64) {
    let SimulationResult::Transient { waveforms, .. } = result else {
        panic!("transient result")
    };
    let levels = waveforms
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(node))
        .map(|(_, waveform)| waveform.y_values.read_whole().unwrap())
        .unwrap_or_else(|| panic!("V({node}) in {:?}", waveforms.keys()));
    (levels[0], levels[levels.len() - 1])
}

/// A deck whose drive reads the table `file`.
fn pwl_file(file: &str) -> String {
    format!("pwl table\nV1 in 0 PWL FILE=\"{file}\"\nR1 in 0 1k\n.end\n")
}

/// A source's table is sealed into the run as its line names it, and the
/// run plays the bytes preparation read: the file is rewritten before the run
/// solves. The table is part of the run's identity.
#[test]
fn a_pwl_table_plays_the_bytes_preparation_sealed() {
    let fixture = Fixture::new();
    let task = transient(3e-9);
    let source = pwl_file("sealed-ramp.csv");
    fixture.write("sealed-ramp.csv", "0 0\n1e-9 2\n");
    let snapshot = prepare(&fixture, &source, &task).unwrap();
    let again = prepare(&fixture, &source, &task).unwrap();
    assert_eq!(snapshot.digest(), again.digest());
    fixture.write("sealed-ramp.csv", "0 5\n1e-9 5\n");
    let edited = prepare(&fixture, &source, &task).unwrap();
    assert_ne!(snapshot.digest(), edited.digest());
    std::fs::remove_file(fixture.0.join("sealed-ramp.csv")).unwrap();
    // A table holds its last level past its last point.
    assert_eq!(first_and_last(&execute(snapshot), "in"), (0.0, 2.0));
}

/// A table kept in memory under the path a line names, as a browser keeps
/// the tables its project stores, is sealed with no file there to read, and a
/// solve that keeps nothing itself plays it from the run.
#[test]
fn a_table_kept_in_memory_is_sealed_and_played_with_no_file() {
    let fixture = Fixture::new();
    let path = format!("kept-{}/bench.csv", AnalysisInstanceId::new());
    rspice_core::device::pwl_file::register_table(path.clone(), Arc::from(&b"0 1\n1e-9 3\n"[..]));
    let prepared = prepare(&fixture, &pwl_file(&path), &transient(3e-9));
    rspice_core::device::pwl_file::unregister_table(&path);
    let snapshot = prepared.unwrap();
    assert!(!fixture.0.join(&path).exists());
    assert!(snapshot.metadata().sealed_data_files.is_empty());
    assert_eq!(first_and_last(&execute(snapshot), "in"), (1.0, 3.0));
}

/// A table neither on disk nor kept in memory is refused at preparation,
/// naming the source and the file.
#[test]
fn a_missing_table_is_refused_at_preparation() {
    let fixture = Fixture::new();
    let error = prepare(&fixture, &pwl_file("absent-table.csv"), &transient(3e-9))
        .expect_err("a missing table is refused")
        .to_string();
    for named in ["'V1'", "absent-table.csv", "cannot be read"] {
        assert!(error.contains(named), "{named}: {error}");
    }
}

/// A table that only an `.if` branch of a subcircuit names is needed once an
/// instance takes the branch. One that is there is kept with the run either
/// way: a swept parameter can bring the branch in.
#[test]
fn a_table_of_a_branch_no_instance_takes_may_be_missing() {
    let fixture = Fixture::new();
    let task = transient(3e-9);
    let deck = |mode: u8| {
        format!(
            "table in a branch\nX1 in 0 drive mode={mode}\nR1 in 0 1k\n\
             .subckt drive p n mode=1\n.if (mode==2)\nV1 p n PWL FILE=\"branch-ramp.csv\"\n\
             .else\nV1 p n 3\n.endif\n.ends\n.end\n"
        )
    };
    let snapshot = prepare(&fixture, &deck(1), &task).expect("no instance reads the table");
    assert_eq!(first_and_last(&execute(snapshot), "in"), (3.0, 3.0));
    let error = prepare(&fixture, &deck(2), &task)
        .expect_err("a missing table is refused")
        .to_string();
    for named in ["'V1'", "'drive'", "branch-ramp.csv", "cannot be read"] {
        assert!(error.contains(named), "{named}: {error}");
    }
    fixture.write("branch-ramp.csv", "0 0\n1e-9 2\n");
    for mode in [1, 2] {
        let limits = ResourceLimits::default();
        let kept = PreparedDataFiles::capture(&deck(mode), Some(&fixture.0), limits, &NoAbort)
            .expect("the table is read");
        assert_eq!(kept.tables.len(), 1, "mode={mode}");
    }
}

/// A run keeps a part family's bridge file as it was at preparation, or that
/// there was none, and the two are different runs. A deck with no folder has
/// none, and is told so once for the family.
#[test]
fn a_part_familys_bridge_file_is_kept_present_or_absent() {
    let deck = "bridge file\n.param vcc=5\nrload mix 0 1k\n.model low d_pulldown\n\
                alow off low\n.model inv d_inverter(family=\"fam\")\nainv off mix inv\n\
                .tran 1n 20n\n.end\n";
    let fixture = Fixture::new();
    let limits = ResourceLimits::default();
    let capture =
        |root| PreparedDataFiles::capture(deck, root, limits, &NoAbort).expect("files are kept");
    let file = |kept: &PreparedDataFiles| {
        kept.files
            .iter()
            .find(|file| file.path == "bridge_fam_d_out.subcir")
            .map(|file| (file.contents.clone(), file.read_from.is_some()))
    };
    let absent = capture(Some(&fixture.0));
    assert_eq!(file(&absent), Some((String::new(), false)));
    fixture.write("bridge_fam_d_out.subcir", "");
    let empty = capture(Some(&fixture.0));
    assert_eq!(file(&empty), Some(("\n".to_owned(), true)));
    assert_ne!(absent.digest(), empty.digest());
    assert_eq!(file(&capture(None)), Some((String::new(), false)));
    let advice = |root| bridge_file_advice(deck, root, limits, &NoAbort).unwrap();
    assert!(advice(Some(fixture.0.as_path())).is_empty());
    let [line] = &advice(None)[..] else {
        panic!("one line for the one family");
    };
    assert!(
        line.contains("'fam'") && line.contains("no folder"),
        "{line}"
    );
}

/// A run never reads the bridge file another run holds under the same name: a
/// run whose own file differs, one that has none, and one with no folder are
/// each refused while it is held, and the last two agree with each other.
#[test]
fn runs_hold_a_part_familys_bridge_file_only_with_runs_that_agree_on_it() {
    let family = format!("held{}", std::process::id());
    let deck = format!(
        "bridge file\nrload mix 0 1k\n.model low d_pulldown\nalow off low\n\
         .model inv d_inverter(family=\"{family}\")\nainv off mix inv\n.tran 1n 20n\n.end\n"
    );
    let limits = ResourceLimits::default();
    let capture = |root: Option<&Path>| {
        PreparedDataFiles::capture(&deck, root, limits, &NoAbort).expect("files are kept")
    };
    let [one, other, bare] = [Fixture::new(), Fixture::new(), Fixture::new()];
    let name = format!("bridge_{family}_d_out.subcir");
    one.write(&name, "* one\n");
    other.write(&name, "* other\n");
    let [one, other, none, no_folder] = [
        capture(Some(&one.0)),
        capture(Some(&other.0)),
        capture(Some(&bare.0)),
        capture(None),
    ];
    let held = one.hold(limits).unwrap();
    for run in [&other, &none, &no_folder] {
        let refused = run.hold(limits).err().expect("the name is held");
        assert!(refused.contains(&name), "{refused}");
    }
    drop(held);
    let held = none.hold(limits).unwrap();
    drop(no_folder.hold(limits).unwrap());
    assert!(one.hold(limits).is_err());
    drop(held);

    // A task's deck may not name a family this run kept nothing for.
    let covered = |deck: &str| one.cover(deck, limits, &NoAbort);
    covered(&deck).unwrap();
    let refused = covered(&deck.replace(&family, "unkept"))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("'unkept'"), "{refused}");
}

/// A bridge template must have the file it includes, so a deck that has no
/// folder, or has no such file in it, is refused by the file's name.
#[test]
fn a_bridge_templates_missing_file_is_refused() {
    let deck = "bridge file\nrload mix 0 1k\n.model low d_pulldown\nalow mix low\n.control\n\
                pre_set auto_bridge_d_out = ( \".include own.sub\" \"xb%d %s %s own\" 1 )\n\
                .endc\n.tran 1n 20n\n.end\n";
    let fixture = Fixture::new();
    for (root, reason) in [
        (None, "no folder of its own"),
        (Some(fixture.0.as_path()), "not found"),
    ] {
        let error = PreparedDataFiles::capture(deck, root, ResourceLimits::default(), &NoAbort)
            .expect_err("the file is missing")
            .to_string();
        assert!(
            error.contains("own.sub") && error.contains(reason),
            "{error}"
        );
    }
}

/// A file named by its full path needs no folder: a template's is kept and
/// used by a deck that is no file of its own.
#[test]
fn a_bridge_templates_full_path_needs_no_folder() {
    let fixture = Fixture::new();
    fixture.write("own.sub", "* own\n");
    let path = fixture
        .0
        .join("own.sub")
        .display()
        .to_string()
        .replace('\\', "/");
    let deck = format!(
        "bridge file\nrload mix 0 1k\n.model low d_pulldown\nalow mix low\n.control\n\
         pre_set auto_bridge_d_out = ( \".include {path}\" \"xb%d %s %s own\" 1 )\n\
         .endc\n.tran 1n 20n\n.end\n"
    );
    let kept = PreparedDataFiles::capture(&deck, None, ResourceLimits::default(), &NoAbort)
        .expect("the full path is read");
    let file = kept.files.iter().find(|file| file.path == path);
    assert!(file.is_some_and(|file| file.contents.contains("* own")));
}

/// A 6 dB pad between matched 50 ohm ports, the signal's level through it
/// `s21`.
fn pad_file(s21: f64) -> String {
    format!("# Hz S RI R 50\n0 0 0 {s21} 0 {s21} 0 0 0\n1e9 0 0 {s21} 0 {s21} 0 0 0\n")
}

fn through_a_pad(card: &str) -> String {
    format!("A pad\nV1 in 0 1\nRS in p1 50\nS1 p1 p2 0 pad\nRL p2 0 50\n{card}\n.end\n")
}

fn level_at_the_load(result: &SimulationResult) -> f64 {
    first_and_last(result, "p2").1
}

/// An N-port's Touchstone file travels with the run: a run solves the bytes
/// preparation read, and a deck whose file changed is a different run.
#[test]
fn a_touchstone_file_is_sealed_into_the_run() {
    let fixture = Fixture::new();
    fixture.write("pad.s2p", &pad_file(0.5));
    let deck = through_a_pad(".model pad S TSTONEFILE=pad.s2p");
    let task = transient(1e-9);
    let first = prepare(&fixture, &deck, &task).unwrap();
    fixture.write("pad.s2p", &pad_file(0.8));
    let second = prepare(&fixture, &deck, &task).unwrap();
    assert_ne!(first.digest(), second.digest());
    std::fs::remove_file(fixture.0.join("pad.s2p")).unwrap();

    let first = level_at_the_load(&execute(first));
    assert!((first - 0.25).abs() < 1e-6, "{first}");
    let second = level_at_the_load(&execute(second));
    assert!((second - 0.4).abs() < 1e-6, "{second}");

    let refusal = prepare(&fixture, &deck, &task).unwrap_err().to_string();
    for named in [
        "model 'PAD' names the Touchstone file \"pad.s2p\"",
        "which cannot be read from",
    ] {
        assert!(refusal.contains(named), "{named}: {refusal}");
    }
}

/// The copy of a project's Touchstone file the engine keeps in memory, as it
/// does in a browser, is what the run seals, whether or not the deck has a
/// folder. The run solves it once the copy is gone.
#[test]
fn a_touchstone_file_kept_in_memory_is_sealed_into_the_run() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    let fixture = Fixture::new();
    let kept = "sealed-from-memory/pad.s2p";
    register_table(kept, pad_file(0.5).into_bytes().into());
    let deck = through_a_pad(&format!(".model pad S TSTONEFILE=\"{kept}\""));
    let sealed =
        PreparedDataFiles::capture(&deck, None, ResourceLimits::default(), &NoAbort).unwrap();
    assert!(!sealed.is_empty());
    let run = prepare(&fixture, &deck, &transient(1e-9)).unwrap();
    unregister_table(kept);
    let level = level_at_the_load(&execute(run));
    assert!((level - 0.25).abs() < 1e-6, "{level}");
}

/// A library's Touchstone file is the one beside the library, though the
/// deck has another of the same name beside it.
#[test]
fn a_touchstone_file_beside_an_included_library_is_found() {
    let fixture = Fixture::new();
    std::fs::create_dir(fixture.0.join("parts")).unwrap();
    fixture.write("parts/pad.s2p", &pad_file(0.5));
    fixture.write("pad.s2p", &pad_file(0.1));
    fixture.write("parts/pads.lib", ".model pad S TSTONEFILE=pad.s2p\n");
    let deck = through_a_pad(".include parts/pads.lib");
    let run = prepare(&fixture, &deck, &transient(1e-9)).unwrap();
    let level = level_at_the_load(&execute(run));
    assert!((level - 0.25).abs() < 1e-6, "{level}");
}
